//! The Now Playing lyrics pane on macOS, drawn on a Core Animation layer over GPUI's view.
//!
//! In GPUI every wheel tick or follow-scroll frame rebuilds the Now Playing element tree and
//! re-renders the whole window, which took the lyrics tab from a few percent of a core to
//! 15–20% while scrolling. Here the lyric lines are Core Animation text layers in a clipped
//! layer over the GPUI view: the GPUI page leaves the same box empty and only reports it.
//! Auto-follow scrolls and line fades run as Core Animation animations on the GPU with no
//! app frames, and a trackpad scroll is a layer move per event — WindowServer composites
//! only the lyrics box. Text stays where the theme, font and box put it; clicks seek, hover
//! brightens a line, and scrolling pauses auto-follow for four seconds as before.

use crate::lyrics::Lyrics;
use gpui::{Bounds, Pixels, Rgba};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAttributedStringNSExtendedStringDrawing, NSAutoresizingMaskOptions, NSCursor, NSEvent, NSFont,
    NSFontAttributeName, NSFontWeightRegular, NSFontWeightSemibold, NSForegroundColorAttributeName, NSLineBreakMode,
    NSMutableParagraphStyle, NSParagraphStyleAttributeName, NSStringDrawingOptions, NSTextAlignment, NSTrackingArea,
    NSTrackingAreaOptions, NSView, NSWindowOrderingMode, NSColor,
};
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::CGColorSpace;
use objc2_foundation::{NSAttributedString, NSAttributedStringKey, NSDictionary, NSNumber, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};
use objc2_quartz_core::{
    CABasicAnimation, CALayer, CAMediaTiming, CAMediaTimingFunction, CATextLayer, CATransaction, kCAAlignmentCenter,
    kCAMediaTimingFunctionEaseInEaseOut, kCATruncationNone, kCAGravityResize, kCAFilterLinear,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;

/// The edge fade band, as in the GPUI pane (`LYRIC_EDGE`).
const EDGE: f32 = 90.;
const FADE: Duration = Duration::from_millis(280);
/// How long after the reader scrolls before auto-follow takes over again.
const HOLD: Duration = Duration::from_secs(4);
/// A slow ease for line-to-line follow scrolls; close to the GPUI exponential ease (9/s).
const SCROLL_DURATION: f64 = 0.55;

/// What the lyrics look like, from the app's current theme and font setting.
#[derive(Clone, Debug, PartialEq)]
pub struct LyricsStyle {
    /// The family name from Settings, or empty for the system font.
    pub font: String,
    pub text: Rgba,
    pub dim: Rgba,
}

struct LineEntry {
    layer: Retained<CATextLayer>,
    /// Top of the line's hit box down from the top of the content, and its height (text
    /// plus the pane's vertical padding).
    top: f32,
    height: f32,
    at: Duration,
}

struct Model {
    content: Retained<CALayer>,
    mask: Retained<CALayer>,
    space: CFRetained<CGColorSpace>,
    lines: Vec<LineEntry>,
    lyrics: Option<Arc<Lyrics>>,
    synced: bool,
    current: Option<usize>,
    hover: Option<usize>,
    /// When the reader last scrolled; auto-follow waits until this passes.
    held_until: Option<Instant>,
    w: f32,
    h: f32,
    total_h: f32,
    offset: f32,
    max_scroll: f32,
    scale: f32,
    font: String,
    text: Rgba,
    dim: Rgba,
    sender: UnboundedSender<Duration>,
    shown: bool,
}

/// A native lyrics view over GPUI's view, driven from the Now Playing page.
pub struct LyricsOverlay {
    view: Retained<LyricsView>,
    model: Rc<RefCell<Model>>,
    parent: Retained<NSView>,
    gpui_view: Retained<NSView>,
}

struct LyricsViewIvars {
    model: RefCell<Option<Rc<RefCell<Model>>>>,
    tracking: RefCell<Option<Retained<NSTrackingArea>>>,
}

define_class!(
    // SAFETY: NSView has no subclassing requirements beyond AppKit's main-thread rules.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "LARPlayerLyricsView"]
    #[ivars = LyricsViewIvars]
    struct LyricsView;

    unsafe impl NSObjectProtocol for LyricsView {}

    impl LyricsView {
        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            let Some(model) = model_of(self) else { return };
            let mut model = model.borrow_mut();
            if !model.shown || model.max_scroll <= 0. {
                return;
            }
            let dy = event.scrollingDeltaY() as f32;
            let delta = if event.hasPreciseScrollingDeltas() { dy } else { dy * 28. };
            // GPUI scrolls down for negative scrollingDeltaY; our offset grows downward.
            model.scroll_by(-delta);
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let Some(model) = model_of(self) else { return };
            let model = model.borrow();
            if !model.shown || !model.synced {
                return;
            }
            let Some(top) = view_local_top(self, event) else { return };
            if let Some(ix) = model.hit(model.visual_offset() + top) {
                let _ = model.sender.send(model.lines[ix].at);
            }
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            mouse_moved(self, event);
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, event: &NSEvent) {
            mouse_moved(self, event);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            let Some(model) = model_of(self) else { return };
            model.borrow_mut().set_hover(None);
            NSCursor::arrowCursor().set();
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: &NSEvent) -> bool {
            false
        }
    }
);

fn model_of(view: &LyricsView) -> Option<Rc<RefCell<Model>>> {
    view.ivars().model.borrow().clone()
}

fn mouse_moved(view: &LyricsView, event: &NSEvent) {
    let Some(model) = model_of(view) else { return };
    let mut model = model.borrow_mut();
    if !model.shown {
        return;
    }
    let Some(top) = view_local_top(view, event) else { return };
    let ix = model.hit(model.visual_offset() + top);
    let hover = ix.filter(|&ix| model.synced && Some(ix) != model.current);
    model.set_hover(hover);
    if model.synced && ix.is_some() {
        NSCursor::pointingHandCursor().set();
    } else {
        NSCursor::arrowCursor().set();
    }
}

/// A mouse event's position in the view, with y down from the top.
fn view_local_top(view: &LyricsView, event: &NSEvent) -> Option<f32> {
    let point = view.convertPoint_fromView(event.locationInWindow(), None);
    let height = view.bounds().size.height as f32;
    Some(height - point.y as f32)
}

impl Model {
    /// The line whose hit box contains `content_y` down from the top of the content.
    fn hit(&self, content_y: f32) -> Option<usize> {
        self.lines.iter().position(|line| content_y >= line.top && content_y < line.top + line.height)
    }

    fn opacity(&self, ix: usize) -> f32 {
        if !self.synced {
            return 0.8;
        }
        if Some(ix) == self.current {
            return 1.0;
        }
        if Some(ix) == self.hover {
            return 0.8;
        }
        0.42
    }

    /// The content layer's y origin for a scroll offset (anchor point (0, 0)).
    fn content_y(&self, offset: f32) -> f64 {
        (self.h - self.total_h + offset) as f64
    }

    fn set_content_position(&self, offset: f32) {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.content.setPosition(CGPoint::new(0., self.content_y(offset)));
        CATransaction::commit();
    }

    /// Where the scroll actually is right now: the in-flight animation's presentation, or
    /// the target when none is running.
    fn visual_offset(&self) -> f32 {
        let key = NSString::from_str("scroll");
        // SAFETY: Called on the main thread with a live layer.
        if unsafe { self.content.animationForKey(&key) }.is_some()
            && let Some(presentation) = unsafe { self.content.presentationLayer() }
        {
            let y = presentation.position().y;
            return (y as f32 - (self.h - self.total_h)).clamp(0., self.max_scroll);
        }
        self.offset
    }

    fn scroll_by(&mut self, delta: f32) {
        if self.max_scroll <= 0. {
            return;
        }
        let visual = self.visual_offset();
        self.content.removeAnimationForKey(&NSString::from_str("scroll"));
        self.offset = (visual + delta).clamp(0., self.max_scroll);
        self.set_content_position(self.offset);
        self.held_until = Some(Instant::now() + HOLD);
        // The line under the pointer moved; clear hover until the mouse moves again.
        if self.hover.take().is_some() {
            self.apply_opacities(false);
        }
    }

    fn animate_scroll(&mut self, target: f32) {
        let target = target.clamp(0., self.max_scroll);
        let from = self.visual_offset();
        if (target - self.offset).abs() < 0.5 && (target - from).abs() < 0.5 {
            return;
        }
        self.offset = target;
        if (target - from).abs() < 0.5 {
            self.content.removeAnimationForKey(&NSString::from_str("scroll"));
            self.set_content_position(target);
            return;
        }
        let from_y = self.content_y(from);
        let to_y = self.content_y(target);
        self.set_content_position(target);
        let animation = CABasicAnimation::animationWithKeyPath(Some(&NSString::from_str("position.y")));
        let from_box = NSNumber::new_f64(from_y);
        let to_box = NSNumber::new_f64(to_y);
        // SAFETY: The animation's from/to values are numbers, matching `position.y`.
        unsafe {
            animation.setFromValue(Some(from_box.as_ref()));
            animation.setToValue(Some(to_box.as_ref()));
        }
        animation.setDuration(SCROLL_DURATION);
        let timing = CAMediaTimingFunction::functionWithName(unsafe { kCAMediaTimingFunctionEaseInEaseOut });
        animation.setTimingFunction(Some(&timing));
        self.content.addAnimation_forKey(&animation, Some(&NSString::from_str("scroll")));
    }

    fn follow_to_current(&mut self) {
        let Some(ix) = self.current.or(Some(0)) else { return };
        let Some(line) = self.lines.get(ix) else { return };
        let centre = line.top + line.height / 2.;
        let target = follow_target(centre, self.h, self.max_scroll);
        self.animate_scroll(target);
    }

    /// Sets whether `ix` is hovered; applies its opacity change immediately.
    fn set_hover(&mut self, ix: Option<usize>) {
        if self.hover == ix {
            return;
        }
        self.hover = ix;
        self.apply_opacities(false);
    }

    /// Moves every line layer's opacity to what the current/hover state asks for. With
    /// `fade`, changed layers cross-fade over [`FADE`]; otherwise they change at once.
    fn apply_opacities(&mut self, fade: bool) {
        let timing = CAMediaTimingFunction::functionWithName(unsafe { kCAMediaTimingFunctionEaseInEaseOut });
        for (ix, line) in self.lines.iter().enumerate() {
            let target = self.opacity(ix);
            let from = line.layer.opacity();
            if (from - target).abs() < 0.001 {
                continue;
            }
            CATransaction::begin();
            CATransaction::setDisableActions(true);
            line.layer.setOpacity(target);
            CATransaction::commit();
            if fade {
                let animation = CABasicAnimation::animationWithKeyPath(Some(&NSString::from_str("opacity")));
                let from_box = NSNumber::new_f64(from as f64);
                let to_box = NSNumber::new_f64(target as f64);
                // SAFETY: The animation's from/to values are numbers, matching `opacity`.
                unsafe {
                    animation.setFromValue(Some(from_box.as_ref()));
                    animation.setToValue(Some(to_box.as_ref()));
                }
                animation.setDuration(FADE.as_secs_f64());
                animation.setTimingFunction(Some(&timing));
                line.layer.addAnimation_forKey(&animation, Some(&NSString::from_str("lyric-fade")));
            }
        }
    }

    /// Lays the lyrics out anew for the current box and style.
    fn rebuild(&mut self, lyrics: &Arc<Lyrics>, style: &LyricsStyle, preserve_offset: bool) {
        for line in self.lines.drain(..) {
            line.layer.removeFromSuperlayer();
        }
        let synced = lyrics.synced;
        self.synced = synced;
        let (size, weight, pad, top_pad, bottom_pad) = if synced {
            (24.0f64, unsafe { NSFontWeightSemibold }, 11.0f32, 160.0f32, 320.0f32)
        } else {
            (18.0f64, unsafe { NSFontWeightRegular }, 4.0f32, EDGE, EDGE)
        };
        let font = if style.font.is_empty() {
            NSFont::systemFontOfSize_weight(size, weight)
        } else {
            NSFont::fontWithName_size(&NSString::from_str(&style.font), size)
                .unwrap_or_else(|| NSFont::systemFontOfSize_weight(size, weight))
        };
        let paragraph = NSMutableParagraphStyle::new();
        paragraph.setAlignment(NSTextAlignment::Center);
        paragraph.setLineBreakMode(NSLineBreakMode::ByWordWrapping);
        let text_ns = NSColor::colorWithSRGBRed_green_blue_alpha(style.text.r as f64, style.text.g as f64, style.text.b as f64, 1.);
        let dim_ns = NSColor::colorWithSRGBRed_green_blue_alpha(style.dim.r as f64, style.dim.g as f64, style.dim.b as f64, 1.);
        // SAFETY: The attribute name statics are AppKit's immutable key constants.
        let keys: [&NSAttributedStringKey; 3] =
            unsafe { [NSFontAttributeName, NSParagraphStyleAttributeName, NSForegroundColorAttributeName] };
        let text_values: [&AnyObject; 3] = [&*font, &*paragraph, &*text_ns];
        let dim_values: [&AnyObject; 3] = [&*font, &*paragraph, &*dim_ns];
        let text_attrs: Retained<NSDictionary<NSAttributedStringKey, AnyObject>> = NSDictionary::from_slices(&keys, &text_values);
        let dim_attrs: Retained<NSDictionary<NSAttributedStringKey, AnyObject>> = NSDictionary::from_slices(&keys, &dim_values);

        let mut measured: Vec<(usize, String, bool, f32, f32)> = Vec::with_capacity(lyrics.lines.len());
        let mut top = top_pad;
        for (ix, line) in lyrics.lines.iter().enumerate() {
            let gap = line.text.trim().is_empty();
            let display = if gap { if synced { "♪".to_string() } else { " ".to_string() } } else { line.text.clone() };
            let ns = NSString::from_str(&display);
            // SAFETY: The string and attributes are valid; the initializer copies them.
            let attr = unsafe {
                NSAttributedString::initWithString_attributes(
                    NSAttributedString::alloc(),
                    &ns,
                    Some(if gap { &dim_attrs } else { &text_attrs }),
                )
            };
            let rect = attr.boundingRectWithSize_options_context(
                CGSize::new(self.w as f64, f64::MAX),
                NSStringDrawingOptions::UsesLineFragmentOrigin | NSStringDrawingOptions::UsesFontLeading,
                None,
            );
            let text_h = (rect.size.height as f32).ceil().max((size as f32) * 1.2).max(1.0) + 2.0;
            let height = text_h + pad * 2.;
            measured.push((ix, display, gap, text_h, top));
            top += height;
        }
        self.total_h = top + bottom_pad;
        self.max_scroll = (self.total_h - self.h).max(0.);
        self.offset = if preserve_offset { self.offset.clamp(0., self.max_scroll) } else { 0. };

        for (ix, display, gap, text_h, line_top) in measured {
            let ns = NSString::from_str(&display);
            let attr = unsafe {
                NSAttributedString::initWithString_attributes(
                    NSAttributedString::alloc(),
                    &ns,
                    Some(if gap { &dim_attrs } else { &text_attrs }),
                )
            };
            let layer = CATextLayer::layer();
            layer.setContentsScale(self.scale as f64);
            layer.setWrapped(true);
            // SAFETY: The constants are immutable Core Animation text constants.
            unsafe {
                layer.setAlignmentMode(kCAAlignmentCenter);
                layer.setTruncationMode(kCATruncationNone);
                layer.setString(Some(attr.as_ref()));
            }
            layer.setFrame(CGRect::new(
                CGPoint::new(0., (self.total_h - line_top - pad - text_h) as f64),
                CGSize::new(self.w as f64, text_h as f64),
            ));
            layer.setOpacity(self.opacity(ix));
            self.content.addSublayer(&layer);
            self.lines.push(LineEntry {
                layer,
                top: line_top,
                height: text_h + pad * 2.,
                at: lyrics.lines[ix].at,
            });
        }
        self.content.setAnchorPoint(CGPoint::new(0., 0.));
        self.content.setBounds(CGRect::new(CGPoint::new(0., 0.), CGSize::new(self.w as f64, self.total_h as f64)));
        self.set_content_position(self.offset);
    }

    /// The top-and-bottom fade gradient, as a 1 x 64 alpha mask stretched over the box.
    fn rebuild_mask(&mut self) {
        let height = self.h.max(1.);
        let edge = (EDGE / height).clamp(0., 0.5);
        let mut pixels = vec![0u8; 64 * 4];
        for (y, pixel) in pixels.chunks_exact_mut(4).enumerate() {
            let t = (y as f32 + 0.5) / 64.;
            let d = t.min(1. - t);
            let alpha = if edge <= 1e-4 { 1. } else { (d / edge).clamp(0., 1.) };
            // Premultiplied black with this alpha: only the alpha shapes the mask.
            pixel[3] = (alpha * 255.).round() as u8;
        }
        let Ok(image) = crate::mac_backdrop::cg_image(&pixels, 1, 64, &self.space, true) else { return };
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        // SAFETY: The mask layer's contents is a CGImage, which the layer retains.
        unsafe { self.mask.setContents(Some(&*(image.as_ref() as *const _ as *const AnyObject))) };
        CATransaction::commit();
    }

    fn set_mask_frame(&self) {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.mask.setFrame(CGRect::new(CGPoint::new(0., 0.), CGSize::new(self.w as f64, self.h as f64)));
        CATransaction::commit();
    }

    fn hide(&mut self, view: &LyricsView) {
        if !self.shown {
            return;
        }
        self.shown = false;
        self.held_until = None;
        self.content.removeAnimationForKey(&NSString::from_str("scroll"));
        self.set_content_position(self.offset);
        view.setHidden(true);
    }

    fn sync(&mut self, view: &LyricsView, w: f32, h: f32, scale: f32, lyrics: Arc<Lyrics>, current: Option<usize>, style: &LyricsStyle) {
        let new_lyrics = self.lyrics.as_ref().is_none_or(|old| !Arc::ptr_eq(old, &lyrics));
        let size_changed = (self.w - w).abs() > 0.01 || (self.h - h).abs() > 0.01 || (self.scale - scale).abs() > 0.001;
        let style_changed = self.font != style.font || self.text != style.text || self.dim != style.dim;
        let need_rebuild = new_lyrics || self.synced != lyrics.synced || size_changed || style_changed;
        let current_changed = self.current != current;

        if new_lyrics {
            // The content layer is rebuilt below; keep the old artwork out of the way.
            self.lyrics = Some(lyrics.clone());
            self.current = None;
            self.hover = None;
            self.held_until = None;
            self.offset = 0.;
            self.content.removeAnimationForKey(&NSString::from_str("scroll"));
        }

        if need_rebuild {
            let keep = if new_lyrics { 0. } else { self.visual_offset() };
            self.content.removeAnimationForKey(&NSString::from_str("scroll"));
            self.w = w;
            self.h = h;
            self.scale = scale;
            self.font = style.font.clone();
            self.text = style.text;
            self.dim = style.dim;
            self.current = current;
            self.offset = keep;
            self.rebuild(&lyrics, style, !new_lyrics);
            self.set_mask_frame();
            self.rebuild_mask();
            self.apply_opacities(false);
        } else if current_changed {
            self.current = current;
            self.apply_opacities(true);
        }

        if !self.shown {
            self.shown = true;
            view.setHidden(false);
        }

        if self.synced {
            let now = Instant::now();
            if let Some(until) = self.held_until {
                if now >= until {
                    self.held_until = None;
                    self.follow_to_current();
                }
            } else if new_lyrics || need_rebuild || current_changed {
                self.follow_to_current();
            }
        }
    }
}

impl LyricsOverlay {
    /// Adds the lyrics view above GPUI's view in `window`, hidden until [`Self::sync`].
    /// Clicks on a synced line send its timestamp through `sender`.
    pub fn new(window: &gpui::Window, sender: UnboundedSender<Duration>) -> Option<Self> {
        let mtm = MainThreadMarker::new()?;
        let handle = <gpui::Window as HasWindowHandle>::window_handle(window).ok()?;
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return None;
        };
        // SAFETY: GPUI's macOS window handle is its live content view; main thread.
        let gpui_ref: &NSView = unsafe { appkit.ns_view.cast::<NSView>().as_ref() };
        // SAFETY: The superview outlives the window's subviews; main thread.
        let parent = unsafe { gpui_ref.superview() }?;
        let gpui_view = unsafe { Retained::retain(appkit.ns_view.as_ptr().cast::<NSView>()) }?;
        let space = CGColorSpace::with_name(Some(unsafe { objc2_core_graphics::kCGColorSpaceSRGB }))?;

        let view = LyricsView::alloc(mtm).set_ivars(LyricsViewIvars {
            model: RefCell::new(None),
            tracking: RefCell::new(None),
        });
        // SAFETY: `initWithFrame:` is NSView's designated initializer and this is the main thread.
        let view: Retained<LyricsView> = unsafe { msg_send![super(view), initWithFrame: gpui_ref.frame()] };
        view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewNotSizable);
        view.setWantsLayer(true);
        view.setHidden(true);
        parent.addSubview_positioned_relativeTo(&view, NSWindowOrderingMode::Above, Some(&gpui_view));
        let host = view.layer()?;
        host.setMasksToBounds(true);
        let content = CALayer::layer();
        content.setAnchorPoint(CGPoint::new(0., 0.));
        content.setBounds(CGRect::new(CGPoint::new(0., 0.), CGSize::new(0., 0.)));
        host.addSublayer(&content);
        let mask = CALayer::layer();
        // SAFETY: The gravity and filter names are immutable Core Animation constants.
        unsafe {
            mask.setContentsGravity(kCAGravityResize);
            mask.setMagnificationFilter(kCAFilterLinear);
            mask.setMinificationFilter(kCAFilterLinear);
        }
        // SAFETY: The mask is a layer of the right type and is retained by the host.
        unsafe { host.setMask(Some(&mask)) };

        let model = Rc::new(RefCell::new(Model {
            content,
            mask,
            space,
            lines: Vec::new(),
            lyrics: None,
            synced: false,
            current: None,
            hover: None,
            held_until: None,
            w: 0.,
            h: 0.,
            total_h: 0.,
            offset: 0.,
            max_scroll: 0.,
            scale: 1.,
            font: String::new(),
            text: Rgba { r: 1., g: 1., b: 1., a: 1. },
            dim: Rgba { r: 1., g: 1., b: 1., a: 1. },
            sender,
            shown: false,
        }));
        *view.ivars().model.borrow_mut() = Some(model.clone());

        let options = NSTrackingAreaOptions::MouseEnteredAndExited
            | NSTrackingAreaOptions::MouseMoved
            | NSTrackingAreaOptions::ActiveInKeyWindow
            | NSTrackingAreaOptions::InVisibleRect;
        // SAFETY: `view` is a live NSView on the main thread and is the tracking area's owner.
        let owner: &AnyObject = unsafe { &*(view.as_ref() as *const LyricsView as *const AnyObject) };
        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                NSRect::new(NSPoint::new(0., 0.), NSSize::new(0., 0.)),
                options,
                Some(owner),
                None,
            )
        };
        view.addTrackingArea(&area);
        *view.ivars().tracking.borrow_mut() = Some(area);
        Some(Self {
            view,
            model,
            parent,
            gpui_view,
        })
    }

    /// Updates the overlay for the box the GPUI lyrics placeholder was laid out in.
    pub fn sync(&mut self, bounds: Bounds<Pixels>, lyrics: Arc<Lyrics>, current: Option<usize>, style: &LyricsStyle, scale: f32) {
        let w = f32::from(bounds.size.width);
        let h = f32::from(bounds.size.height);
        if w < 1. || h < 1. {
            self.hide();
            return;
        }
        let gpui_frame = self.gpui_view.frame();
        let x = gpui_frame.origin.x + f32::from(bounds.origin.x) as f64;
        let y = if self.parent.isFlipped() {
            gpui_frame.origin.y + f32::from(bounds.origin.y) as f64
        } else {
            gpui_frame.origin.y + gpui_frame.size.height - f32::from(bounds.origin.y) as f64 - h as f64
        };
        self.view.setFrame(NSRect::new(NSPoint::new(x, y), NSSize::new(w as f64, h as f64)));
        self.model.borrow_mut().sync(&self.view, w, h, scale, lyrics, current, style);
    }

    /// Hides the overlay (another tab, view or popup is showing instead).
    pub fn hide(&mut self) {
        self.model.borrow_mut().hide(&self.view);
    }
}

impl Drop for LyricsOverlay {
    fn drop(&mut self) {
        self.view.removeFromSuperview();
    }
}

/// Where auto-follow puts the line whose centre is `centre` down the content: a little
/// above the middle of the view, clamped to the scrollable range.
fn follow_target(centre: f32, view_h: f32, max_scroll: f32) -> f32 {
    (centre - view_h * 0.38).clamp(0., max_scroll)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follow_puts_the_line_a_little_above_the_middle() {
        // A 500 point tall box: the reading line is at 190; a line centred at 300 scrolls 110.
        assert_eq!(follow_target(300., 500., 1000.), 110.);
        assert_eq!(follow_target(50., 500., 1000.), 0., "never before the top");
        assert_eq!(follow_target(900., 500., 500.), 500., "never past the end");
    }

    #[test]
    fn scroll_lines_hit_their_own_band() {
        let lines = [(0., 46.), (46., 46.), (92., 46.)];
        let hit = |y: f32| lines.iter().position(|&(top, h)| y >= top && y < top + h);
        assert_eq!(hit(0.), Some(0));
        assert_eq!(hit(45.9), Some(0));
        assert_eq!(hit(46.), Some(1));
        assert_eq!(hit(137.9), Some(2));
        assert_eq!(hit(138.), None);
    }
}
