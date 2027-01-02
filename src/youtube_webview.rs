//! Ephemeral native Windows Edge WebView2 sign-in host for YouTube Music, plus an
//! invisible ~2-second silent refresher for Google's short-lived `*PSIDTS` / DBSC cookies.
//!
//! Adapted from LiveLARP's `webview_auth.rs`: the WebView2 process is torn down immediately
//! after harvesting cookies so zero browser process stays resident during playback, while
//! the profile directory on disk preserves Google's `accounts.google.com` session so silent
//! background refreshes can re-mint expired cookies without asking the user to sign in again.

use std::path::{Path, PathBuf};

use anyhow::Result;

/// Persistent WebView2 profile directory for YouTube Music sign-in & silent cookie refreshes.
pub fn profile_dir() -> PathBuf {
    crate::config::dir().join("ytmusic-webview")
}

/// Deletes the saved YouTube Music WebView2 profile (called when the user removes YouTube Music).
pub fn wipe_profile() {
    wipe_profile_at(&profile_dir());
}

pub fn wipe_profile_at(dir: &Path) {
    if dir.exists() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Opens a visible native WebView2 window for Google / YouTube Music sign-in, harvests the
/// signed-in `music.youtube.com` cookie header, and immediately tears down WebView2.
#[cfg(target_os = "windows")]
pub fn sign_in_interactive() -> Result<String> {
    win_impl::run_youtube_webview(&profile_dir(), true)
}

#[cfg(not(target_os = "windows"))]
pub fn sign_in_interactive() -> Result<String> {
    anyhow::bail!("Persistent WebView2 sign-in is only used on Windows")
}

/// Spawns a hidden 1x1 WebView2 pointed at `https://music.youtube.com/` using the saved
/// profile so Edge can run Google's real JS cookie rotation / DBSC handshake, harvests fresh
/// cookies, and immediately tears down WebView2.
#[cfg(target_os = "windows")]
pub fn silent_refresh() -> Result<String> {
    let dir = profile_dir();
    if !dir.exists() {
        anyhow::bail!("no saved YouTube Music WebView2 profile to refresh");
    }
    win_impl::run_youtube_webview(&dir, false)
}

#[cfg(not(target_os = "windows"))]
pub fn silent_refresh() -> Result<String> {
    anyhow::bail!("Silent WebView2 refresh is only available on Windows")
}

/// Formats harvested `(name, value)` pairs into a validated `Cookie` header string.
pub(crate) fn format_cookie_header(pairs: &[(String, String)]) -> Result<String> {
    let raw = pairs
        .iter()
        .filter(|(k, v)| !k.trim().is_empty() && !v.trim().is_empty())
        .map(|(k, v)| format!("{}={}", k.trim(), v.trim()))
        .collect::<Vec<_>>()
        .join("; ");
    crate::youtube::validate_cookies(&raw)
}

#[cfg(target_os = "windows")]
mod win_impl {
    use std::cell::RefCell;
    use std::path::Path;
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    use anyhow::Result;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2, ICoreWebView2_2,
        ICoreWebView2Controller, ICoreWebView2CookieList, ICoreWebView2Environment,
    };
    use webview2_com::{
        CreateCoreWebView2ControllerCompletedHandler,
        CreateCoreWebView2EnvironmentCompletedHandler, GetCookiesCompletedHandler, take_pwstr,
    };
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
        GetClientRect, GetMessageW, KillTimer, MSG, PostQuitMessage, RegisterClassW, SW_HIDE,
        SW_SHOW, SetTimer, ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WM_CLOSE, WM_DESTROY,
        WM_SIZE, WM_TIMER, WNDCLASSW, WS_OVERLAPPEDWINDOW, WS_POPUP,
    };
    use windows::core::{HSTRING, Interface, PCWSTR, PWSTR};

    use super::format_cookie_header;

    const TIMER_ID: usize = 1;
    const POLL_MS: u32 = 450;
    /// Give `music.youtube.com` a brief moment during silent refresh so Google's JS
    /// `RotateCookies` / DBSC script can update `__Secure-*PSIDTS` before harvesting.
    const SILENT_SETTLE: Duration = Duration::from_millis(1800);
    const SILENT_TIMEOUT: Duration = Duration::from_secs(9);

    unsafe extern "system" fn auth_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_CLOSE => {
                let _ = unsafe { DestroyWindow(hwnd) };
                LRESULT(0)
            }
            WM_DESTROY => {
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    fn create_auth_window(title: &str, visible: bool) -> Result<HWND> {
        let class_name = HSTRING::from("LARPlayer_WebView2Auth");
        let hinstance = unsafe { GetModuleHandleW(None)? };
        let wc = WNDCLASSW {
            lpfnWndProc: Some(auth_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassW(&wc);
        }
        let style = if visible {
            WS_OVERLAPPEDWINDOW
        } else {
            WS_POPUP
        };
        let (w, h) = if visible { (540, 740) } else { (1, 1) };
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                PCWSTR(class_name.as_ptr()),
                PCWSTR(HSTRING::from(title).as_ptr()),
                style,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                w,
                h,
                None,
                None,
                Some(hinstance.into()),
                None,
            )?
        };
        unsafe {
            let _ = ShowWindow(hwnd, if visible { SW_SHOW } else { SW_HIDE });
        }
        Ok(hwnd)
    }

    fn init_webview(
        hwnd: HWND,
        profile_dir: &Path,
        start_url: &str,
    ) -> Result<(ICoreWebView2Controller, ICoreWebView2)> {
        std::fs::create_dir_all(profile_dir)?;
        let user_data = HSTRING::from(profile_dir.as_os_str());

        let env: ICoreWebView2Environment = {
            let env_out: Rc<RefCell<Option<ICoreWebView2Environment>>> =
                Rc::new(RefCell::new(None));
            let env_out_cb = env_out.clone();
            CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
                Box::new(move |handler| unsafe {
                    CreateCoreWebView2EnvironmentWithOptions(
                        PCWSTR::null(),
                        PCWSTR(user_data.as_ptr()),
                        None,
                        &handler,
                    )
                    .map_err(webview2_com::Error::WindowsError)
                }),
                Box::new(move |hr, env| {
                    hr?;
                    *env_out_cb.borrow_mut() = env;
                    Ok(())
                }),
            )?;
            let taken = env_out.borrow_mut().take();
            taken.ok_or_else(|| anyhow::anyhow!("WebView2 environment creation returned None"))?
        };

        let controller: ICoreWebView2Controller = {
            let ctrl_out: Rc<RefCell<Option<ICoreWebView2Controller>>> =
                Rc::new(RefCell::new(None));
            let ctrl_out_cb = ctrl_out.clone();
            CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
                Box::new(move |handler| unsafe {
                    env.CreateCoreWebView2Controller(hwnd, &handler)
                        .map_err(webview2_com::Error::WindowsError)
                }),
                Box::new(move |hr, ctrl| {
                    hr?;
                    *ctrl_out_cb.borrow_mut() = ctrl;
                    Ok(())
                }),
            )?;
            let taken = ctrl_out.borrow_mut().take();
            taken.ok_or_else(|| anyhow::anyhow!("WebView2 controller creation returned None"))?
        };

        let mut rect = RECT::default();
        unsafe {
            let _ = GetClientRect(hwnd, &mut rect);
            controller.SetBounds(rect)?;
        }
        let webview = unsafe { controller.CoreWebView2()? };
        let url_h = HSTRING::from(start_url);
        unsafe {
            webview.Navigate(PCWSTR(url_h.as_ptr()))?;
        }
        Ok((controller, webview))
    }

    fn current_url(webview: &ICoreWebView2) -> String {
        let mut pwstr = PWSTR::null();
        if unsafe { webview.Source(&mut pwstr) }.is_ok() {
            take_pwstr(pwstr)
        } else {
            String::new()
        }
    }

    fn fetch_cookies_async(
        webview: &ICoreWebView2,
        target_uri: &str,
        out: Rc<RefCell<Option<Vec<(String, String)>>>>,
    ) {
        let Ok(wv2) = webview.cast::<ICoreWebView2_2>() else {
            return;
        };
        let Ok(mgr) = (unsafe { wv2.CookieManager() }) else {
            return;
        };
        let uri_h = HSTRING::from(target_uri);
        let handler = GetCookiesCompletedHandler::create(Box::new(
            move |hr, list: Option<ICoreWebView2CookieList>| {
                if hr.is_err() {
                    return Ok(());
                }
                let Some(list) = list else {
                    return Ok(());
                };
                let mut count = 0u32;
                if unsafe { list.Count(&mut count) }.is_err() {
                    return Ok(());
                }
                let mut pairs = Vec::with_capacity(count as usize);
                for idx in 0..count {
                    let Ok(cookie) = (unsafe { list.GetValueAtIndex(idx) }) else {
                        continue;
                    };
                    let mut name_p = PWSTR::null();
                    let mut val_p = PWSTR::null();
                    if unsafe { cookie.Name(&mut name_p) }.is_err()
                        || unsafe { cookie.Value(&mut val_p) }.is_err()
                    {
                        continue;
                    }
                    pairs.push((take_pwstr(name_p), take_pwstr(val_p)));
                }
                *out.borrow_mut() = Some(pairs);
                Ok(())
            },
        ));
        let _ = unsafe { mgr.GetCookies(PCWSTR(uri_h.as_ptr()), &handler) };
    }

    pub fn run_youtube_webview(profile_dir: &Path, interactive: bool) -> Result<String> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let result = run_youtube_inner(profile_dir, interactive);
        unsafe {
            CoUninitialize();
        }
        result
    }

    fn run_youtube_inner(profile_dir: &Path, interactive: bool) -> Result<String> {
        let start_url = if interactive {
            crate::youtube::LOGIN_URL
        } else {
            "https://music.youtube.com/"
        };
        let hwnd = create_auth_window("Sign in to YouTube Music", interactive)?;
        let (controller, webview) = init_webview(hwnd, profile_dir, start_url)?;
        let latest_cookies: Rc<RefCell<Option<Vec<(String, String)>>>> =
            Rc::new(RefCell::new(None));
        let started = Instant::now();
        let mut landed_at: Option<Instant> = None;

        unsafe {
            SetTimer(Some(hwnd), TIMER_ID, POLL_MS, None);
        }

        let mut harvested: Option<String> = None;
        let mut msg = MSG::default();
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
            if msg.message == WM_SIZE {
                let mut rect = RECT::default();
                unsafe {
                    let _ = GetClientRect(hwnd, &mut rect);
                    let _ = controller.SetBounds(rect);
                }
            }
            if msg.message == WM_TIMER && msg.wParam.0 == TIMER_ID {
                let src = current_url(&webview);
                let on_music = src.starts_with("https://music.youtube.com");
                if on_music && landed_at.is_none() {
                    landed_at = Some(Instant::now());
                }
                let settled = interactive
                    || landed_at.is_some_and(|t| t.elapsed() >= SILENT_SETTLE);

                if let Some(pairs) = latest_cookies.borrow_mut().take()
                    && on_music
                    && settled
                    && let Ok(header) = format_cookie_header(&pairs)
                {
                    harvested = Some(header);
                    let _ = unsafe { DestroyWindow(hwnd) };
                } else {
                    if !interactive && started.elapsed() > SILENT_TIMEOUT {
                        let _ = unsafe { DestroyWindow(hwnd) };
                    }
                    if on_music && settled {
                        fetch_cookies_async(
                            &webview,
                            "https://music.youtube.com/",
                            latest_cookies.clone(),
                        );
                    }
                }
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_ID);
            let _ = controller.Close();
        }
        drop(webview);
        drop(controller);

        harvested.ok_or_else(|| {
            if interactive {
                anyhow::anyhow!("Sign-in window closed before Google finished signing in.")
            } else {
                anyhow::anyhow!("Silent YouTube Music WebView2 refresh timed out")
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_cookie_header_validates_and_filters_empty_pairs() {
        let pairs = vec![
            ("SAPISID".into(), "abc/123".into()),
            ("SID".into(), "xyz".into()),
            ("EMPTY".into(), "   ".into()),
        ];
        let header = format_cookie_header(&pairs).unwrap();
        assert_eq!(header, "SAPISID=abc/123; SID=xyz");
    }

    #[test]
    fn format_cookie_header_rejects_unsigned_cookies() {
        let pairs = vec![("VISITOR_INFO1_LIVE".into(), "guest".into())];
        assert!(format_cookie_header(&pairs).is_err());
    }

    #[test]
    fn wipe_profile_at_removes_saved_directory() {
        let dir = std::env::temp_dir().join(format!("larplayer-wv-test-{}", fastrand::u64(..)));
        std::fs::create_dir_all(dir.join("EBWebView")).unwrap();
        std::fs::write(dir.join("EBWebView").join("Cookies"), b"test").unwrap();
        assert!(dir.exists());
        wipe_profile_at(&dir);
        assert!(!dir.exists());
    }
}
