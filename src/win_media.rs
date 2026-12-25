//! Windows System Media Transport Controls (SMTC) for hardware media keys and the media overlay.
use crate::provider::{Track, TrackId};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{self, UnboundedReceiver};
use windows::{
    Foundation::{TimeSpan, TypedEventHandler},
    Media::{
        MediaPlaybackStatus, MediaPlaybackType, PlaybackPositionChangeRequestedEventArgs,
        SystemMediaTransportControls, SystemMediaTransportControlsButton,
        SystemMediaTransportControlsButtonPressedEventArgs,
        SystemMediaTransportControlsTimelineProperties,
    },
    Win32::{
        Foundation::HWND,
        System::WinRT::{ISystemMediaTransportControlsInterop, RoGetActivationFactory},
    },
    core::{HSTRING, Ref},
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    Play,
    Pause,
    #[allow(dead_code)]
    Toggle,
    Stop,
    Previous,
    Next,
    Seek(Duration),
}

struct Published {
    id: TrackId,
    playing: bool,
    position: Duration,
    at: Instant,
}

impl Published {
    fn expected(&self) -> Duration {
        if self.playing {
            self.position.saturating_add(self.at.elapsed())
        } else {
            self.position
        }
    }
}

pub struct Controls {
    smtc: Option<SystemMediaTransportControls>,
    button_token: Option<i64>,
    seek_token: Option<i64>,
    published: Option<Published>,
}

impl Controls {
    pub fn new(window: &gpui::Window) -> (Self, UnboundedReceiver<Command>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let hwnd = match HasWindowHandle::window_handle(window).map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Win32(handle)) => HWND(handle.hwnd.get() as *mut _),
            _ => {
                return (
                    Self {
                        smtc: None,
                        button_token: None,
                        seek_token: None,
                        published: None,
                    },
                    rx,
                );
            }
        };
        let smtc = Self::init_smtc(hwnd).ok();
        let mut button_token = None;
        let mut seek_token = None;
        if let Some(smtc) = &smtc {
            let _ = smtc.SetIsEnabled(true);
            let _ = smtc.SetIsPlayEnabled(true);
            let _ = smtc.SetIsPauseEnabled(true);
            let _ = smtc.SetIsStopEnabled(true);
            let _ = smtc.SetIsNextEnabled(true);
            let _ = smtc.SetIsPreviousEnabled(true);

            let tx_btn = tx.clone();
            let handler = TypedEventHandler::new(
                move |_: Ref<SystemMediaTransportControls>,
                      args: Ref<SystemMediaTransportControlsButtonPressedEventArgs>| {
                    if let Ok(args) = args.ok()
                        && let Ok(button) = args.Button()
                    {
                        let cmd = match button {
                            SystemMediaTransportControlsButton::Play => Some(Command::Play),
                            SystemMediaTransportControlsButton::Pause => Some(Command::Pause),
                            SystemMediaTransportControlsButton::Stop => Some(Command::Stop),
                            SystemMediaTransportControlsButton::Next => Some(Command::Next),
                            SystemMediaTransportControlsButton::Previous => Some(Command::Previous),
                            _ => None,
                        };
                        if let Some(cmd) = cmd {
                            let _ = tx_btn.send(cmd);
                        }
                    }
                    Ok(())
                },
            );
            button_token = smtc.ButtonPressed(&handler).ok();

            let tx_seek = tx;
            let seek_handler = TypedEventHandler::new(
                move |_: Ref<SystemMediaTransportControls>,
                      args: Ref<PlaybackPositionChangeRequestedEventArgs>| {
                    if let Ok(args) = args.ok()
                        && let Ok(ts) = args.RequestedPlaybackPosition()
                    {
                        let ticks = ts.Duration.max(0) as u64;
                        let _ = tx_seek.send(Command::Seek(Duration::from_nanos(ticks * 100)));
                    }
                    Ok(())
                },
            );
            seek_token = smtc.PlaybackPositionChangeRequested(&seek_handler).ok();
        }
        (
            Self {
                smtc,
                button_token,
                seek_token,
                published: None,
            },
            rx,
        )
    }

    fn init_smtc(hwnd: HWND) -> windows::core::Result<SystemMediaTransportControls> {
        let class = HSTRING::from("Windows.Media.SystemMediaTransportControls");
        // SAFETY: WinRT activation factory for SystemMediaTransportControls, queried for
        // ISystemMediaTransportControlsInterop and bound to our live HWND.
        unsafe {
            let interop: ISystemMediaTransportControlsInterop = RoGetActivationFactory(&class)?;
            interop.GetForWindow(hwnd)
        }
    }

    pub fn update(&mut self, track: Option<&Track>, position: Duration, playing: bool) {
        let Some(smtc) = &self.smtc else {
            return;
        };
        let Some(track) = track else {
            self.clear();
            return;
        };
        if let Some(old) = &self.published {
            if old.id == track.id
                && old.playing == playing
                && old.expected().abs_diff(position) < Duration::from_millis(500)
            {
                return;
            }
        } else if !playing {
            return;
        }

        let _ = smtc.SetPlaybackStatus(if playing {
            MediaPlaybackStatus::Playing
        } else {
            MediaPlaybackStatus::Paused
        });

        let track_changed = self
            .published
            .as_ref()
            .is_none_or(|old| old.id != track.id);
        if track_changed && let Ok(updater) = smtc.DisplayUpdater() {
            let _ = updater.SetType(MediaPlaybackType::Music);
            if let Ok(music) = updater.MusicProperties() {
                let _ = music.SetTitle(&HSTRING::from(&track.title));
                let _ = music.SetArtist(&HSTRING::from(&track.artist));
                let _ = music.SetAlbumTitle(&HSTRING::from(&track.album));
            }
            let _ = updater.Update();
        }

        if track.duration > 0
            && let Ok(timeline) = SystemMediaTransportControlsTimelineProperties::new()
        {
            let to_ticks = |d: Duration| (d.as_nanos() / 100).min(i64::MAX as u128) as i64;
            let end = Duration::from_secs(track.duration as u64);
            let _ = timeline.SetStartTime(TimeSpan { Duration: 0 });
            let _ = timeline.SetMinSeekTime(TimeSpan { Duration: 0 });
            let _ = timeline.SetEndTime(TimeSpan {
                Duration: to_ticks(end),
            });
            let _ = timeline.SetMaxSeekTime(TimeSpan {
                Duration: to_ticks(end),
            });
            let _ = timeline.SetPosition(TimeSpan {
                Duration: to_ticks(position.min(end)),
            });
            let _ = smtc.UpdateTimelineProperties(&timeline);
        }

        self.published = Some(Published {
            id: track.id.clone(),
            playing,
            position,
            at: Instant::now(),
        });
    }

    fn clear(&mut self) {
        if self.published.take().is_some()
            && let Some(smtc) = &self.smtc
        {
            let _ = smtc.SetPlaybackStatus(MediaPlaybackStatus::Stopped);
            if let Ok(updater) = smtc.DisplayUpdater() {
                let _ = updater.ClearAll();
                let _ = updater.Update();
            }
        }
    }
}

impl Drop for Controls {
    fn drop(&mut self) {
        self.clear();
        if let Some(smtc) = &self.smtc {
            if let Some(token) = self.button_token.take() {
                let _ = smtc.RemoveButtonPressed(token);
            }
            if let Some(token) = self.seek_token.take() {
                let _ = smtc.RemovePlaybackPositionChangeRequested(token);
            }
            let _ = smtc.SetIsEnabled(false);
        }
    }
}
