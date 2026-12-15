//! macOS render window. Opens a native window sized from the first frame and
//! blits the latest frame each tick. The window owns the main thread; the network
//! thread decodes each frame (JPEG or H.264) and drops the latest one into a
//! shared slot, so a brief backlog collapses to the current frame instead of
//! replaying stale ones. It also grabs mouse/keyboard input and forwards it as
//! device-space messages.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use fast_image_resize::images::{Image, ImageRef};
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use minifb::{MouseButton, MouseMode, ScaleMode, Window, WindowOptions};

use crate::clipboard;
use crate::input::{map_to_norm, InputFrame};
use crate::protocol::{self, KeyCode, MessageType, SystemAction, TouchPhase};
use crate::sidebar;
use crate::video::DecodedFrame;

/// Where the network thread drops the most recent decoded frame (latest only).
///
/// The bytes variant is what `--record`, `--snapshot` and the software paths use.
pub type FrameSlot = Arc<Mutex<Option<DecodedFrame>>>;

pub fn new_frame_slot() -> FrameSlot {
    Arc::new(Mutex::new(None))
}

/// The mirror's frame slot: a decoded picture that still lives on the GPU.
///
/// Separate from `FrameSlot` because the two cannot be the same thing without
/// paying for the copy this path exists to avoid: turning a CVPixelBuffer into a
/// `Vec<u32>` is exactly the work Metal renders around.
#[cfg(target_os = "macos")]
pub type SurfaceSlot = Arc<Mutex<Option<SurfaceFrame>>>;

/// One decoded frame, held as a GPU surface.
#[cfg(target_os = "macos")]
pub struct SurfaceFrame {
    pub surface: crate::h264::PixelSurface,
    pub width: usize,
    pub height: usize,
    /// Quarter turns needed to show it upright (portrait capture, rotated display).
    pub turns: u8,
    /// When the payload arrived off the wire. Used to measure how long a frame
    /// spends waiting between being received and being presented.
    pub received: std::time::Instant,
}

#[cfg(target_os = "macos")]
pub fn new_surface_slot() -> SurfaceSlot {
    Arc::new(Mutex::new(None))
}

#[cfg(target_os = "macos")]
impl SurfaceFrame {
    /// MJPEG arrives as pixels, not a surface. Kept as pixels and drawn through
    /// the same renderer with a texture upload, so the window has one path for
    /// presenting and only the source of the image differs.
    pub fn from_pixels(frame: DecodedFrame, turns: u8, received: std::time::Instant) -> Self {
        SurfaceFrame {
            surface: crate::h264::PixelSurface::from_pixels(frame.buf, frame.width, frame.height),
            width: frame.width,
            height: frame.height,
            turns,
            received,
        }
    }
}

fn send_action(tx: &Sender<InputFrame>, action: SystemAction) {
    let _ = tx.send(InputFrame::new(
        MessageType::SystemAction,
        protocol::encode_system_action(action),
    ));
}

fn send_key(tx: &Sender<InputFrame>, code: protocol::KeyCode) {
    let _ = tx.send(InputFrame::new(
        MessageType::InputKey,
        protocol::encode_key(code),
    ));
}

/// Per-session clipboard bookkeeping, shared between the change poll and the Cmd+V
/// handler. A change whose hash we already synced is just the echo of what the
/// device gave us (or our own paste), so we don't re-send it.
#[derive(Default)]
struct ClipState {
    last_change_count: i64,
    last_synced_hash: Option<u64>,
}

/// Send a clipboard set: `[flags:u8][utf8]`, flags bit0 means paste after setting.
fn send_clipboard_set(tx: &Sender<InputFrame>, text: &str, paste: bool) {
    let mut p = Vec::with_capacity(1 + text.len());
    p.push(if paste { 0x01 } else { 0x00 });
    p.extend_from_slice(text.as_bytes());
    let _ = tx.send(InputFrame::new(MessageType::ClipboardSet, p));
}

/// Push the host clipboard to the device then paste it, so cross-device paste
/// carries the right text. Falls back to a plain iOS paste if the host
/// clipboard isn't usable text (empty, too large, or no display). Shared by
/// the Cmd/Ctrl+V shortcut and the sidebar Paste button.
fn paste_now(tx: &Sender<InputFrame>, clip: &Arc<Mutex<ClipState>>) {
    match clipboard::read_text() {
        Some(text) if !text.is_empty() && text.len() <= clipboard::MAX_CLIPBOARD_BYTES => {
            if let Ok(mut st) = clip.lock() {
                st.last_synced_hash = Some(clipboard::hash_text(&text));
            }
            send_clipboard_set(tx, &text, true);
        }
        _ => send_key(tx, KeyCode::Paste),
    }
}

/// Translate a sidebar button press into the same messages its matching
/// keyboard shortcut sends.
fn dispatch_sidebar_action(
    tx: &Sender<InputFrame>,
    clip: &Arc<Mutex<ClipState>>,
    action: sidebar::Action,
) {
    use sidebar::Action::*;
    match action {
        Home => send_action(tx, SystemAction::Home),
        Lock => send_action(tx, SystemAction::Lock),
        AppSwitcher => send_action(tx, SystemAction::AppSwitcher),
        Rotate => send_action(tx, SystemAction::RotateLeft),
        Back => send_action(tx, SystemAction::Back),
        SelectAll => send_key(tx, KeyCode::SelectAll),
        Copy => send_key(tx, KeyCode::Copy),
        Paste => paste_now(tx, clip),
        Cut => send_key(tx, KeyCode::Cut),
        Undo => send_key(tx, KeyCode::Undo),
    }
}

/// Put a clipboard value the device sent into the Mac pasteboard, recording the
/// hash and change count so our own poll doesn't echo it back.
fn apply_remote_clipboard(text: &str, clip: &Arc<Mutex<ClipState>>) {
    if text.is_empty() {
        return;
    }
    let h = clipboard::hash_text(text);
    let mut st = clip.lock().unwrap();
    if st.last_synced_hash == Some(h) {
        return; // already have it
    }
    st.last_synced_hash = Some(h);
    st.last_change_count = clipboard::write_text(text);
}

/// If the Mac clipboard changed to new text, push it to the device.
fn poll_clipboard(tx: &Sender<InputFrame>, clip: &Arc<Mutex<ClipState>>) {
    let cc = clipboard::change_count();
    {
        let mut st = clip.lock().unwrap();
        if cc == st.last_change_count {
            return;
        }
        st.last_change_count = cc;
    }
    let text = match clipboard::read_text() {
        Some(t) if !t.is_empty() && t.len() <= clipboard::MAX_CLIPBOARD_BYTES => t,
        _ => return,
    };
    let h = clipboard::hash_text(&text);
    {
        let mut st = clip.lock().unwrap();
        if st.last_synced_hash == Some(h) {
            return; // already in sync (our own paste / device echo)
        }
        st.last_synced_hash = Some(h);
    }
    send_clipboard_set(tx, &text, false);
}

#[cfg(target_os = "macos")]
unsafe fn nsstring_to_string(ns: *mut objc::runtime::Object) -> String {
    use objc::{msg_send, sel, sel_impl};
    let utf8: *const std::os::raw::c_char = msg_send![ns, UTF8String];
    if utf8.is_null() {
        return String::new();
    }
    std::ffi::CStr::from_ptr(utf8)
        .to_string_lossy()
        .into_owned()
}

/// Capture the Mac keyboard and forward it to the device. minifb only implements
/// `keyDown:`, and macOS routes Cmd+letter through `performKeyEquivalent:` which
/// minifb never sees, so a local event monitor is the only way to reliably see
/// every key-down. We sort each one out: Cmd+J/L/T/R are system actions,
/// Cmd+A/C/V/X/Z are iOS editing shortcuts, Enter/Backspace/Tab/Esc/arrows are
/// editing keys, everything else is text (the layout-resolved characters, so any
/// keyboard layout already gave us the right glyph). Handled events are swallowed.
#[cfg(target_os = "macos")]
fn install_key_monitor(tx: Sender<InputFrame>, clip: Arc<Mutex<ClipState>>) {
    use block::ConcreteBlock;
    use objc::runtime::Object;
    use objc::{class, msg_send, sel, sel_impl};

    const NS_EVENT_MASK_KEY_DOWN: u64 = 1 << 10;
    const NS_CMD: u64 = 1 << 20; // NSEventModifierFlagCommand

    let handler = ConcreteBlock::new(move |event: *mut Object| -> *mut Object {
        let nil: *mut Object = std::ptr::null_mut();
        unsafe {
            let flags: u64 = msg_send![event, modifierFlags];
            let repeat: bool = msg_send![event, isARepeat];

            if (flags & NS_CMD) != 0 {
                if repeat {
                    return nil; // Cmd combos never auto-repeat into the device
                }
                let chars: *mut Object = msg_send![event, charactersIgnoringModifiers];
                let len: u64 = if chars.is_null() {
                    0
                } else {
                    msg_send![chars, length]
                };
                if len >= 1 {
                    let ch: u16 = msg_send![chars, characterAtIndex: 0u64];
                    let mut handled = true;
                    match ch as u8 {
                        b'j' | b'J' => send_action(&tx, SystemAction::Home),
                        b'l' | b'L' => send_action(&tx, SystemAction::Lock),
                        b't' | b'T' => send_action(&tx, SystemAction::AppSwitcher),
                        b'r' | b'R' => send_action(&tx, SystemAction::RotateLeft),
                        b'a' | b'A' => send_key(&tx, KeyCode::SelectAll),
                        b'c' | b'C' => send_key(&tx, KeyCode::Copy),
                        b'v' | b'V' => paste_now(&tx, &clip),
                        b'x' | b'X' => send_key(&tx, KeyCode::Cut),
                        b'z' | b'Z' => send_key(&tx, KeyCode::Undo),
                        _ => handled = false,
                    }
                    if handled {
                        return nil;
                    }
                }
                return event; // other Cmd combos: let macOS have them
            }

            // Editing keys (no Cmd), by macOS virtual keycode.
            let keycode: u16 = msg_send![event, keyCode];
            // Esc maps to the iOS back gesture, not a literal Escape key.
            if keycode == 53 {
                send_action(&tx, SystemAction::Back);
                return nil;
            }
            let special = match keycode {
                36 | 76 => Some(KeyCode::Enter),
                51 => Some(KeyCode::Backspace),
                48 => Some(KeyCode::Tab),
                123 => Some(KeyCode::Left),
                124 => Some(KeyCode::Right),
                125 => Some(KeyCode::Down),
                126 => Some(KeyCode::Up),
                _ => None,
            };
            if let Some(k) = special {
                send_key(&tx, k);
                return nil;
            }

            // Everything else is text: forward the resolved characters.
            let chars: *mut Object = msg_send![event, characters];
            if !chars.is_null() {
                let s = nsstring_to_string(chars);
                if !s.is_empty() && !s.chars().all(char::is_control) {
                    let _ = tx.send(InputFrame::new(
                        MessageType::InputText,
                        protocol::encode_text(&s),
                    ));
                    return nil;
                }
            }
        }
        event
    });
    let handler = handler.copy();
    unsafe {
        let _: *mut Object = msg_send![class!(NSEvent),
            addLocalMonitorForEventsMatchingMask: NS_EVENT_MASK_KEY_DOWN
            handler: &*handler];
    }
    std::mem::forget(handler);
}

#[cfg(not(target_os = "macos"))]
fn install_key_monitor(_tx: Sender<InputFrame>, _clip: Arc<Mutex<ClipState>>) {}

/// Clicks the Mac delivered since the last frame, in order.
///
/// minifb is poll based: it drains every pending `NSEvent` inside `update()` and
/// only then leaves `get_mouse_down()` reflecting the *final* state. A quick tap
/// produces `mouseDown` and `mouseUp` in the same drain, so a frame that polls
/// afterwards sees the button already up and the tap disappears; only a press
/// held across a frame boundary ever registers. That is why a trackpad tap needs
/// physical pressure (which holds the press longer) while dragging works fine.
///
/// This monitor records the edges as they arrive instead of sampling a level.
#[cfg(target_os = "macos")]
#[derive(Default)]
struct ClickQueue {
    events: Mutex<Vec<ClickEvent>>,
}

#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug)]
enum ClickEvent {
    Down(f32, f32),
    Up(f32, f32),
}

#[cfg(target_os = "macos")]
impl ClickQueue {
    fn push(&self, event: ClickEvent) {
        self.events.lock().unwrap().push(event);
    }

    fn drain(&self) -> Vec<ClickEvent> {
        std::mem::take(&mut *self.events.lock().unwrap())
    }
}

/// The queue the macOS monitor fills. Only macOS has a producer, so the static (and
/// the whole click path in pump_input) is macOS-only.
#[cfg(target_os = "macos")]
static CLICKS: std::sync::OnceLock<Arc<ClickQueue>> = std::sync::OnceLock::new();

#[cfg(target_os = "macos")]
fn click_queue() -> Arc<ClickQueue> {
    CLICKS
        .get_or_init(|| Arc::new(ClickQueue::default()))
        .clone()
}

/// Watch the window's own press/release events and queue them for `pump_input`.
///
/// A local monitor runs before the event is dispatched, so these edges are
/// recorded even though minifb will clear the button state a moment later. The
/// event is passed through untouched: the window still needs its normal handling.
#[cfg(target_os = "macos")]
fn install_click_monitor() {
    use block::ConcreteBlock;
    use objc::runtime::Object;
    use objc::{class, msg_send, sel, sel_impl};

    const NS_EVENT_MASK_LEFT_DOWN: u64 = 1 << 1;
    const NS_EVENT_MASK_LEFT_UP: u64 = 1 << 2;

    let queue = click_queue();
    let handler = ConcreteBlock::new(move |event: *mut Object| -> *mut Object {
        unsafe {
            // 1 = NSEventTypeLeftMouseDown, 4 = NSEventTypeLeftMouseUp.
            let kind: u64 = msg_send![event, type];
            let is_down = match kind {
                1 => true,
                4 => false,
                _ => return event,
            };
            // locationInWindow is bottom-left origin; the touch mapping wants
            // top-left. Flip using the same content height minifb uses for its
            // own mouse position, so both paths agree to the pixel.
            let point: cocoa::foundation::NSPoint = msg_send![event, locationInWindow];
            let window: *mut Object = msg_send![event, window];
            let height: f64 = if window.is_null() {
                0.0
            } else {
                const TITLED: u64 = 1 << 0;
                let frame: cocoa::foundation::NSRect = msg_send![window, frame];
                let content: cocoa::foundation::NSRect = msg_send![
                    class!(NSWindow),
                    contentRectForFrameRect: frame
                    styleMask: TITLED
                ];
                content.size.height
            };
            let x = point.x as f32;
            let y = (height - point.y as f64) as f32;
            queue.push(if is_down {
                ClickEvent::Down(x, y)
            } else {
                ClickEvent::Up(x, y)
            });
        }
        event
    });
    let handler = handler.copy();
    unsafe {
        let _: *mut Object = msg_send![class!(NSEvent),
            addLocalMonitorForEventsMatchingMask: NS_EVENT_MASK_LEFT_DOWN | NS_EVENT_MASK_LEFT_UP
            handler: &*handler];
    }
    std::mem::forget(handler);
}

#[cfg(not(target_os = "macos"))]
fn install_click_monitor() {}

/// Forwards typed characters from minifb's input callback to the device as text.
/// It tracks Ctrl from the same key-event stream (via `set_key_state`) and drops
/// characters while Ctrl is held, so a shortcut like Ctrl+C isn't also typed. This
/// is needed because minifb's backends disagree: X11 hands us a C0 control code for
/// Ctrl+letter (caught by `is_control`), but Wayland resolves the bare keysym and
/// hands us the plain letter, which `is_control` wouldn't catch.
#[cfg(not(target_os = "macos"))]
struct TextForwarder {
    tx: Sender<InputFrame>,
    ctrl: bool,
}

#[cfg(not(target_os = "macos"))]
impl minifb::InputCallback for TextForwarder {
    fn add_char(&mut self, uni_char: u32) {
        if self.ctrl {
            return;
        }
        if let Some(c) = char::from_u32(uni_char) {
            if !c.is_control() {
                let _ = self.tx.send(InputFrame::new(
                    MessageType::InputText,
                    protocol::encode_text(&c.to_string()),
                ));
            }
        }
    }

    fn set_key_state(&mut self, key: minifb::Key, state: bool) {
        if matches!(key, minifb::Key::LeftCtrl | minifb::Key::RightCtrl) {
            self.ctrl = state;
        }
    }
}

/// Register text-input forwarding on the window. minifb's callback is per-window,
/// so this must run again after the window is recreated on rotation. macOS uses
/// the global `install_key_monitor` instead, so there it's a no-op.
#[cfg(not(target_os = "macos"))]
fn attach_text_input(window: &mut Window, tx: &Sender<InputFrame>) {
    window.set_input_callback(Box::new(TextForwarder {
        tx: tx.clone(),
        ctrl: false,
    }));
}

#[cfg(target_os = "macos")]
fn attach_text_input(_window: &mut Window, _tx: &Sender<InputFrame>) {}

/// Poll this frame's keys and forward shortcuts and editing keys, mirroring the
/// macOS monitor but with Ctrl as the modifier (macOS uses Cmd). Text itself goes
/// through `TextForwarder`; here we handle Esc (back), Enter/Tab, the repeating
/// Backspace/arrows, and the Ctrl combos. macOS routes all of this through
/// `install_key_monitor`, so this is Linux/Windows only.
#[cfg(not(target_os = "macos"))]
fn pump_keys(window: &Window, tx: &Sender<InputFrame>, clip: &Arc<Mutex<ClipState>>) {
    use minifb::{Key, KeyRepeat};

    let ctrl = window.is_key_down(Key::LeftCtrl) || window.is_key_down(Key::RightCtrl);

    // One-shot keys: shortcuts and the editing keys that shouldn't auto-repeat.
    for key in window.get_keys_pressed(KeyRepeat::No) {
        if ctrl {
            match key {
                Key::J => send_action(tx, SystemAction::Home),
                Key::L => send_action(tx, SystemAction::Lock),
                Key::T => send_action(tx, SystemAction::AppSwitcher),
                Key::R => send_action(tx, SystemAction::RotateLeft),
                Key::A => send_key(tx, KeyCode::SelectAll),
                Key::C => send_key(tx, KeyCode::Copy),
                Key::V => paste_now(tx, clip),
                Key::X => send_key(tx, KeyCode::Cut),
                Key::Z => send_key(tx, KeyCode::Undo),
                _ => {}
            }
        } else {
            match key {
                Key::Escape => send_action(tx, SystemAction::Back),
                Key::Enter | Key::NumPadEnter => send_key(tx, KeyCode::Enter),
                Key::Tab => send_key(tx, KeyCode::Tab),
                _ => {}
            }
        }
    }

    // Repeating keys: held Backspace and arrows keep firing. On a key's first frame
    // it shows up in both KeyRepeat::No and ::Yes, so these keys must stay out of the
    // one-shot match above, or they'd fire twice that frame. Keep the two sets disjoint.
    if !ctrl {
        for key in window.get_keys_pressed(KeyRepeat::Yes) {
            match key {
                Key::Backspace => send_key(tx, KeyCode::Backspace),
                Key::Left => send_key(tx, KeyCode::Left),
                Key::Right => send_key(tx, KeyCode::Right),
                Key::Up => send_key(tx, KeyCode::Up),
                Key::Down => send_key(tx, KeyCode::Down),
                _ => {}
            }
        }
    }
}

/// Window size for a `w`x`h` device frame at the given scale, clamped to at most
/// about 92% of the screen while keeping the aspect ratio. `sidebar_w` is a
/// fixed-width budget (the button panel) added on top of the scaled content,
/// not stretched with it; the returned width includes it.
fn scaled_fit(w: usize, h: usize, scale: f32, sidebar_w: usize) -> (usize, usize) {
    let (sw, sh) = screen_visible_size();
    let (max_w, max_h) = (
        ((sw * 0.92) as f32 - sidebar_w as f32).max(160.0),
        (sh * 0.92) as f32,
    );
    let tw = w as f32 * scale;
    let th = h as f32 * scale;
    let clamp = (max_w / tw).min(max_h / th).min(1.0);
    (
        ((tw * clamp) as usize).max(160) + sidebar_w,
        ((th * clamp) as usize).max(160),
    )
}

/// Open a render window with the given content size. We recreate the window on
/// rotation instead of resizing it, because minifb only updates its tracked size
/// on a live user drag. A programmatic resize would leave the size (and so the
/// rendering and touch mapping) stale.
fn open_window(title: &str, w: usize, h: usize) -> Result<Window> {
    let mut window = Window::new(
        title,
        w,
        h,
        WindowOptions {
            resize: true,
            // The buffer we present is already window-sized and letterboxed (see
            // `scale_frame`), so Stretch blits it 1:1.
            scale_mode: ScaleMode::Stretch,
            ..WindowOptions::default()
        },
    )
    .context("could not open the render window")?;
    window.set_target_fps(60);
    Ok(window)
}

/// Become a regular Dock app and set its icon (the icon is embedded in the
/// binary). Call this before the window opens so the Dock shows our icon from the
/// start instead of briefly flashing the default executable one. Main thread only.
#[cfg(target_os = "macos")]
pub fn set_app_icon() {
    use objc::runtime::{Object, BOOL};
    use objc::{class, msg_send, sel, sel_impl};
    const ICON: &[u8] = include_bytes!("../assets/AppIcon.png");
    unsafe {
        let app: *mut Object = msg_send![class!(NSApplication), sharedApplication];
        if app.is_null() {
            return;
        }
        // NSApplicationActivationPolicyRegular = 0.
        let _: BOOL = msg_send![app, setActivationPolicy: 0isize];
        let data: *mut Object =
            msg_send![class!(NSData), dataWithBytes: ICON.as_ptr() length: ICON.len()];
        if data.is_null() {
            return;
        }
        let image: *mut Object = msg_send![class!(NSImage), alloc];
        let image: *mut Object = msg_send![image, initWithData: data];
        if image.is_null() {
            return;
        }
        let _: () = msg_send![app, setApplicationIconImage: image];
    }
}

#[cfg(not(target_os = "macos"))]
pub fn set_app_icon() {}

/// The window's backing scale (2.0 on retina). minifb reports its size in points
/// but samples with nearest-neighbor, so to stay sharp we scale our buffer up to
/// the real backing pixel resolution.
#[cfg(target_os = "macos")]
fn backing_scale(window: &Window) -> f32 {
    use objc::runtime::Object;
    use objc::{msg_send, sel, sel_impl};
    unsafe {
        let handle = window.get_window_handle();
        if handle.is_null() {
            return 2.0;
        }
        let nswindow = handle as *mut Object;
        let scale: f64 = msg_send![nswindow, backingScaleFactor];
        if scale >= 1.0 {
            scale as f32
        } else {
            2.0
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn backing_scale(_window: &Window) -> f32 {
    1.0
}

/// The main screen's usable size in points (menu bar and dock excluded). Used to
/// fit the window on screen. Otherwise macOS clamps an over-tall window's height
/// and the device ends up letterboxed with side bars.
#[cfg(target_os = "macos")]
fn screen_visible_size() -> (f64, f64) {
    use cocoa::foundation::NSRect;
    use objc::runtime::Object;
    use objc::{class, msg_send, sel, sel_impl};
    unsafe {
        let screen: *mut Object = msg_send![class!(NSScreen), mainScreen];
        if screen.is_null() {
            return (1440.0, 900.0);
        }
        let frame: NSRect = msg_send![screen, visibleFrame];
        (frame.size.width, frame.size.height)
    }
}

#[cfg(not(target_os = "macos"))]
fn screen_visible_size() -> (f64, f64) {
    (1440.0, 900.0)
}

/// Bilinearly scale `src` into the `[0, content_w)` columns of `dst`, a
/// `stride`-wide by `out_h`-tall buffer that also holds the sidebar past
/// `content_w`. Keeps the device aspect ratio and centers it with black bars
/// (letterbox) within that column range; `dst` must already be cleared to the
/// letterbox color. minifb's `AspectRatioStretch` can't do this letterboxing
/// for us, as its POSIX scaler shears the image when the buffer is taller
/// than the window (it swaps width/height into `image_resize_linear_stride`),
/// so we letterbox ourselves and blit the result 1:1 with `Stretch`.
fn scale_frame(src: &DecodedFrame, content_w: usize, out_h: usize, stride: usize, dst: &mut [u32]) {
    let content_w = content_w.max(1);
    let out_h = out_h.max(1);

    let scale = (content_w as f32 / src.width as f32).min(out_h as f32 / src.height as f32);
    let dw = ((src.width as f32 * scale) as usize).clamp(1, content_w);
    let dh = ((src.height as f32 * scale) as usize).clamp(1, out_h);
    let x_off = (content_w - dw) / 2;
    let y_off = (out_h - dh) / 2;

    // 1:1 is the common case (the window opens at the frame's own size), and a
    // convolution filter over a scale of exactly 1 is pure waste: it multiplies
    // and accumulates a kernel that reduces to picking one pixel. A row copy is
    // the same picture.
    if src.width == dw && src.height == dh {
        for y in 0..dh {
            let src_row = &src.buf[y * src.width..(y + 1) * src.width];
            let dst_start = (y + y_off) * stride + x_off;
            dst[dst_start..dst_start + dw].copy_from_slice(src_row);
        }
        return;
    }

    let inv_x = src.width as f32 / dw as f32;
    let inv_y = src.height as f32 / dh as f32;
    let last_x = src.width - 1;
    let last_y = src.height - 1;
    for y in 0..dh {
        let fy = ((y as f32 + 0.5) * inv_y - 0.5).max(0.0);
        let y0 = (fy as usize).min(last_y);
        let y1 = (y0 + 1).min(last_y);
        let wy = fy - y0 as f32;
        let srow0 = y0 * src.width;
        let srow1 = y1 * src.width;
        let drow = (y + y_off) * stride + x_off;
        for x in 0..dw {
            let fx = ((x as f32 + 0.5) * inv_x - 0.5).max(0.0);
            let x0 = (fx as usize).min(last_x);
            let x1 = (x0 + 1).min(last_x);
            let wx = fx - x0 as f32;
            dst[drow + x] = bilerp(
                src.buf[srow0 + x0],
                src.buf[srow0 + x1],
                src.buf[srow1 + x0],
                src.buf[srow1 + x1],
                wx,
                wy,
            );
        }
    }
}

/// Zero everything outside the rectangle the content scaler fills: the bars above
/// and below the fitted frame, and the margins either side.
///
/// The window buffer is reused across frames, and only the scaler's rectangle is
/// rewritten each time, so without this a frame with a different aspect ratio
/// would leave the previous one showing in those regions. It walks the border
/// bands rather than the whole buffer, which is what makes dropping the
/// clear()+resize() worth doing.
fn clear_letterbox(buf: &mut [u32], stride: usize, content_w: usize, src_w: usize, src_h: usize) {
    if stride == 0 || buf.is_empty() {
        return;
    }
    let total_h = buf.len() / stride;
    let scale = (content_w as f32 / src_w.max(1) as f32).min(total_h as f32 / src_h.max(1) as f32);
    let dw = ((src_w as f32 * scale) as usize).clamp(1, content_w);
    let dh = ((src_h as f32 * scale) as usize).clamp(1, total_h);
    let x_off = (content_w - dw) / 2;
    let y_off = (total_h - dh) / 2;

    // Full-width bands above and below the picture.
    for row in (0..y_off).chain(y_off + dh..total_h) {
        let start = row * stride;
        buf[start..start + stride].fill(0);
    }
    // Margins beside it. The sidebar occupies everything from content_w on, so
    // stop at content_w.
    if x_off > 0 || x_off + dw < content_w {
        for row in y_off..y_off + dh {
            let start = row * stride;
            if x_off > 0 {
                buf[start..start + x_off].fill(0);
            }
            let right = start + x_off + dw;
            if right < start + content_w {
                buf[right..start + content_w].fill(0);
            }
        }
    }
}

/// Options for `scale_frame_fast`. Bilinear is closer to the scalar fallback
/// and cheaper than the crate's default Lanczos3 (1.9-2.4x faster in our
/// measurements; the ratio depends on the CPU). It isn't bit-exact with
/// `scale_frame`: the convolution widens its support when downscaling, while
/// `bilerp` always samples 2 taps. Alpha is ignored because frames carry
/// 0x00RRGGBB, and premultiplying by a zero alpha would black out the picture.
fn fast_resize_options() -> ResizeOptions {
    // Interpolation, not Convolution: bilinear only ever needs a fixed 2x2 kernel,
    // and `Interpolation` is the variant that says so. `Convolution` computes a
    // per-output-pixel kernel from the scale factor, which buys nothing here and
    // showed up in a profile as the largest single CPU consumer in the process.
    ResizeOptions::new()
        .resize_alg(ResizeAlg::Interpolation(FilterType::Bilinear))
        .use_alpha(false)
}

/// SIMD path for the content area. Returns false when the resizer can't accept
/// the buffers (for example on an unexpected pixel format), so the caller can
/// fall back to the scalar scaler above.
#[allow(clippy::too_many_arguments)]
fn scale_frame_fast(
    src: &DecodedFrame,
    content_w: usize,
    out_h: usize,
    stride: usize,
    dst: &mut [u32],
    resizer: &mut Resizer,
    opts: &ResizeOptions,
    scratch: &mut Vec<u32>,
) -> bool {
    let content_w = content_w.max(1);
    let out_h = out_h.max(1);
    let scale = (content_w as f32 / src.width as f32).min(out_h as f32 / src.height as f32);
    let dw = ((src.width as f32 * scale) as usize).clamp(1, content_w);
    let dh = ((src.height as f32 * scale) as usize).clamp(1, out_h);
    let x_off = (content_w - dw) / 2;
    let y_off = (out_h - dh) / 2;

    // 1:1 needs no filter. This is the normal case: the window opens at the
    // frame's own size, and a convolution over scale == 1 still runs a kernel per
    // pixel. Copy the rows instead.
    if src.width == dw && src.height == dh {
        for y in 0..dh {
            let src_row = &src.buf[y * src.width..(y + 1) * src.width];
            let dst_start = (y + y_off) * stride + x_off;
            dst[dst_start..dst_start + dw].copy_from_slice(src_row);
        }
        return true;
    }

    let src_bytes: &[u8] = bytemuck::cast_slice(&src.buf);
    let Ok(src_img) = ImageRef::new(
        src.width as u32,
        src.height as u32,
        src_bytes,
        PixelType::U8x4,
    ) else {
        return false;
    };

    scratch.resize(dw * dh, 0);
    let dst_bytes: &mut [u8] = bytemuck::cast_slice_mut(&mut scratch[..dw * dh]);
    let Ok(mut dst_img) = Image::from_slice_u8(dw as u32, dh as u32, dst_bytes, PixelType::U8x4)
    else {
        return false;
    };
    if resizer.resize(&src_img, &mut dst_img, opts).is_err() {
        return false;
    }

    // The window buffer is wider than the content (sidebar on the right) and
    // letterboxed vertically, so copy the resized rows into place.
    for y in 0..dh {
        let src_row = &scratch[y * dw..(y + 1) * dw];
        let dst_start = (y + y_off) * stride + x_off;
        dst[dst_start..dst_start + dw].copy_from_slice(src_row);
    }
    true
}

#[inline]
fn bilerp(p00: u32, p10: u32, p01: u32, p11: u32, wx: f32, wy: f32) -> u32 {
    let mut out = 0u32;
    let mut shift = 0;
    while shift <= 16 {
        let c00 = ((p00 >> shift) & 0xff) as f32;
        let c10 = ((p10 >> shift) & 0xff) as f32;
        let c01 = ((p01 >> shift) & 0xff) as f32;
        let c11 = ((p11 >> shift) & 0xff) as f32;
        let top = c00 + (c10 - c00) * wx;
        let bot = c01 + (c11 - c01) * wx;
        let v = (top + (bot - top) * wy) as u32;
        out |= (v & 0xff) << shift;
        shift += 8;
    }
    out
}

/// Run the window loop on the calling (main) thread until the window closes or
/// `stop` is set. Blits the latest frame and forwards input each iteration.
/// The Metal renderer, as the shim in metal_view.m exposes it.
///
/// The handle is opaque: the shim owns the layer, the pipeline and the texture
/// cache, and this only decides what to draw and when.
#[cfg(target_os = "macos")]
mod metal {
    use std::ffi::c_void;

    pub struct Renderer {
        raw: *mut c_void,
    }

    extern "C" {
        fn ioscpy_renderer_new(
            ns_window: *mut c_void,
            content_view: *mut c_void,
            width: i32,
            height: i32,
        ) -> *mut c_void;
        fn ioscpy_renderer_set_content(
            handle: *mut c_void,
            x: i32,
            y: i32,
            w: i32,
            h: i32,
            clear_r: f32,
            clear_g: f32,
            clear_b: f32,
        );
        fn ioscpy_renderer_sync_size(handle: *mut c_void);
        fn ioscpy_renderer_set_sidebar(handle: *mut c_void, pixels: *const c_void, w: i32, h: i32);
        fn ioscpy_renderer_drawable_size(handle: *mut c_void, w: *mut i32, h: *mut i32) -> i32;
        fn ioscpy_renderer_submit_surface(handle: *mut c_void, pixel_buffer: *mut c_void);
        fn ioscpy_renderer_draw(handle: *mut c_void) -> i32;
        fn ioscpy_renderer_free(handle: *mut c_void);
    }

    impl Renderer {
        /// Attach a layer-backed view over the window's content view.
        ///
        /// Takes the NSWindow pointer minifb hands out and its content view; the
        /// view is *not* replaced, because minifb still owns the event handling.
        pub fn new(window: &minifb::Window, width: usize, height: usize) -> Option<Self> {
            let ns_window = window.get_window_handle();
            if ns_window.is_null() {
                return None;
            }
            let raw = unsafe {
                ioscpy_renderer_new(
                    ns_window,
                    content_view(ns_window),
                    width as i32,
                    height as i32,
                )
            };
            if raw.is_null() {
                None
            } else {
                Some(Renderer { raw })
            }
        }

        /// Tell the renderer where the picture goes, in drawable pixels from the
        /// top left.
        ///
        /// The drawable is sized from the view (which the window server may put on
        /// a 2x display), so its size is read back rather than assumed: the window's
        /// point size is not the number of pixels being drawn.
        pub fn set_content(&self, x: i32, y: i32, w: i32, h: i32) {
            unsafe {
                ioscpy_renderer_set_content(self.raw, x, y, w, h, 0.08, 0.08, 0.09);
            }
        }

        /// Upload the sidebar strip (0xAARRGGBB u32 pixels, w*h).
        pub fn set_sidebar(&self, pixels: &[u32], w: usize, h: usize) {
            if w == 0 || h == 0 || pixels.len() < w * h {
                return;
            }
            unsafe {
                ioscpy_renderer_set_sidebar(
                    self.raw,
                    pixels.as_ptr().cast::<c_void>(),
                    w as i32,
                    h as i32,
                )
            }
        }

        /// Sync the drawable to the view's size and return it in pixels.
        pub fn sync_size(&self) -> (i32, i32) {
            unsafe {
                ioscpy_renderer_sync_size(self.raw);
                let mut w = 0;
                let mut h = 0;
                ioscpy_renderer_drawable_size(self.raw, &mut w, &mut h);
                (w, h)
            }
        }

        /// Hand over a decoded picture. Takes ownership of the reference.
        pub fn submit(&self, pixel_buffer: *mut c_void) {
            unsafe { ioscpy_renderer_submit_surface(self.raw, pixel_buffer) }
        }

        /// Draw the pending frame. False when there was nothing to draw.
        pub fn draw(&self) -> bool {
            unsafe { ioscpy_renderer_draw(self.raw) != 0 }
        }
    }

    impl Drop for Renderer {
        fn drop(&mut self) {
            unsafe { ioscpy_renderer_free(self.raw) }
        }
    }

    /// contentView of an NSWindow.
    ///
    /// The selector has to come from the runtime. Passing a C string straight to
    /// objc_msgSend "works" only by accident: the runtime compares the pointer it
    /// is given against its own interned selectors, and aborts when it doesn't
    /// match ("selector does not match selector known to Objective C runtime").
    fn content_view(ns_window: *mut c_void) -> *mut c_void {
        unsafe {
            let name = sel_registerName(c"contentView".as_ptr());
            objc_msg(ns_window, name)
        }
    }

    extern "C" {
        fn sel_registerName(name: *const std::ffi::c_char) -> *mut c_void;
        #[link_name = "objc_msgSend"]
        fn objc_msg(receiver: *mut c_void, selector: *mut c_void) -> *mut c_void;
    }
}

/// The mirror window: minifb owns the window and its events, a CAMetalLayer over
/// its content view does the pixels.
///
/// The alternative is what this replaced, and it was expensive for a reason that
/// has nothing to do with video: every frame had to be assembled in CPU memory at
/// the window's backing resolution, then handed to minifb, which copied it into a
/// Metal texture anyway. A 2x retina window means ~14 MB per frame, four times the
/// pixels of the picture, all of it touched by the CPU.
///
/// Here the decoded picture stays in the CVPixelBuffer the decoder produced, which
/// is IOSurface backed and therefore already a texture as far as Metal is
/// concerned. Nothing but the final composite touches it, and the GPU does that.
#[cfg(target_os = "macos")]
pub fn run_window(
    title: &str,
    frames: SurfaceSlot,
    stop: Arc<AtomicBool>,
    input_tx: Sender<InputFrame>,
    clip_in: Receiver<String>,
) -> Result<()> {
    let first = match wait_for_first_surface(&frames, &stop) {
        Some(f) => f,
        None => return Ok(()),
    };

    let (sw, sh) = screen_visible_size();
    let (sw, sh) = (sw as f32, sh as f32);
    let long = first.width.max(first.height).max(1) as f32;
    let short = first.width.min(first.height).max(1) as f32;
    let display_scale = ((sh * 0.92) / long).min((sw * 0.92) / short);
    let (win_w, win_h) = scaled_fit(first.width, first.height, display_scale, sidebar::WIDTH);
    let mut window = open_window(title, win_w, win_h)?;

    let mut renderer = match metal::Renderer::new(&window, win_w, win_h) {
        Some(r) => r,
        None => {
            // No Metal: fall back rather than showing a blank window. The renderer
            // is the fast path, not the only path.
            crate::warn!("could not create the Metal renderer; falling back to software");
            // Same window loop, pixels recovered from the surface. Slower, but a
            // failure here should not mean no picture at all.
            let pixels = new_frame_slot();
            let src = frames.clone();
            let px = pixels.clone();
            let stop_fb = stop.clone();
            std::thread::spawn(move || {
                while !stop_fb.load(Ordering::Relaxed) {
                    if let Some(f) = src.lock().unwrap().take() {
                        // to_pixels handles both kinds: MJPEG already has pixels, and
                        // an H.264 surface is copied out here, which is the cost this
                        // whole path exists to avoid but is still better than no
                        // picture at all.
                        if let Some((buf, w, h)) = f.surface.to_pixels() {
                            *px.lock().unwrap() = Some(DecodedFrame {
                                buf,
                                width: w,
                                height: h,
                            });
                        }
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
            return run_window_software(title, pixels, stop, input_tx, clip_in);
        }
    };

    let clip = Arc::new(Mutex::new(ClipState::default()));
    install_key_monitor(input_tx.clone(), clip.clone());
    install_click_monitor();
    attach_text_input(&mut window, &input_tx);

    // The picture's own size, used for touch mapping. Kept separate from the
    // window size because the renderer letterboxes it.
    let base_dims = (first.width, first.height);
    let mut dims = base_dims;
    let mut last_dims = base_dims;
    let mut turns = first.turns;
    let mut input = InputState::default();
    let mut last_clip_poll = Instant::now();
    let mut sidebar_px: Vec<u32> = Vec::new();
    let mut last_sidebar = None;
    let mut pending = Some(first);
    let mut last_size = window.get_size();
    let mut frame_age_sum = 0.0f64;
    let mut frame_age_count = 0u32;
    let mut age_report = Instant::now();

    while window.is_open() && !stop.load(Ordering::Relaxed) {
        if let Some(f) = frames.lock().unwrap().take() {
            dims = (f.width, f.height);
            turns = f.turns;
            // Age at the moment of drawing: the frame waited for the window loop
            // (at most a tick) plus however long the decoder took.
            frame_age_sum += f.received.elapsed().as_secs_f64() * 1000.0;
            frame_age_count += 1;
            pending = Some(f);
        }

        // Rotation changes the picture's shape, so the window has to follow or the
        // phone ends up with bars on the wrong sides. minifb won't track a
        // programmatic resize, so a fresh window is the reliable way to follow it,
        // and the renderer has to be rebuilt with it: it is attached to that
        // window's view.
        if dims != last_dims {
            last_dims = dims;
            let (nw, nh) = scaled_fit(dims.0, dims.1, display_scale, sidebar::WIDTH);
            let pos = window.get_position();
            if let Ok(mut w) = open_window(title, nw, nh) {
                w.set_position(pos.0, pos.1);
                attach_text_input(&mut w, &input_tx);
                window = w;
                match metal::Renderer::new(&window, nw, nh) {
                    Some(r) => renderer = r,
                    None => {
                        // Losing Metal mid-session is not worth a second fallback
                        // path; say so and stop rather than mirror nothing.
                        crate::warn!("could not rebuild the Metal renderer after rotating");
                        break;
                    }
                }
                // A new layer has no sidebar texture, so force the upload.
                sidebar_px.clear();
                last_sidebar = None;
            }
        }

        let (gw, gh) = window.get_size();
        if (gw, gh) != last_size {
            last_size = (gw, gh);
        }
        let content_w = gw.saturating_sub(sidebar::WIDTH).max(1);

        let input_ctx = InputCtx {
            content_w,
            win_h: gh,
            tx: &input_tx,
            clip: &clip,
        };
        // Touch mapping needs a DecodedFrame's dimensions; the surface path has
        // them without the pixels, so pass the shape through a stub.
        let (nx, ny) = window.get_mouse_pos(MouseMode::Clamp).unwrap_or((0.0, 0.0));
        pump_input_surface(&window, dims, turns, &mut input, &input_ctx, (nx, ny));

        // The picture occupies everything left of the sidebar strip. The drawable
        // is the picture's own size (1x), and the window server scales it up, so
        // the geometry here is in device pixels rather than window points.
        let _ = (&mut sidebar_px, &mut last_sidebar);
        // The picture fills everything left of the sidebar strip. Work in the
        // drawable's own pixels: it is sized from the view, so on a 2x display it is
        // twice the window's point size, and mixing the two puts the picture at
        // half scale in the top-left corner.
        let (drawable_w, drawable_h) = renderer.sync_size();
        if drawable_w > 0 && drawable_h > 0 {
            let sb_px =
                (sidebar::WIDTH as f32 * drawable_w as f32 / gw.max(1) as f32).round() as i32;
            renderer.set_content(0, 0, (drawable_w - sb_px).max(1), drawable_h.max(1));

            // The strip is a fixed 56 points wide, drawn at the drawable's scale so
            // it stays sharp on a retina display.
            let scale = drawable_w as f32 / gw.max(1) as f32;
            let strip_w = (sidebar::WIDTH as f32 * scale).round().max(1.0) as usize;
            if last_sidebar != input.sidebar_down || sidebar_px.is_empty() {
                sidebar_px.clear();
                sidebar_px.resize(strip_w * drawable_h as usize, 0);
                sidebar::draw_into(
                    &mut sidebar_px,
                    strip_w,
                    0,
                    strip_w,
                    drawable_h as usize,
                    input.sidebar_down,
                );
                renderer.set_sidebar(&sidebar_px, strip_w, drawable_h as usize);
                last_sidebar = input.sidebar_down;
            }
        }
        if let Some(frame) = pending.take() {
            // Ownership moves to the renderer: it holds the surface until the GPU
            // has drawn it. Passing the borrowed pointer here and letting `frame`
            // drop at the end of this block released the same buffer twice.
            renderer.submit(frame.surface.into_raw());
        }
        renderer.draw();

        if crate::logging::debug_enabled()
            && age_report.elapsed().as_secs() >= 2
            && frame_age_count > 0
        {
            crate::info!(
                "presented {:.1} fps, frame age {:.0} ms",
                frame_age_count as f64 / age_report.elapsed().as_secs_f64(),
                frame_age_sum / frame_age_count as f64
            );
            frame_age_sum = 0.0;
            frame_age_count = 0;
            age_report = Instant::now();
        }

        // Keep the event loop alive on frames with nothing new to show.
        window.update();

        if last_clip_poll.elapsed() >= Duration::from_millis(300) {
            last_clip_poll = Instant::now();
            poll_clipboard(&input_tx, &clip);
        }
        while let Ok(text) = clip_in.try_recv() {
            apply_remote_clipboard(&text, &clip);
        }
    }

    stop.store(true, Ordering::Relaxed);
    Ok(())
}

/// The minifb loop: assemble the frame in CPU memory and hand minifb a `&[u32]`.
///
/// Used off macOS always, and on macOS as the fallback when Metal is unavailable.
fn run_window_software(
    title: &str,
    frames: FrameSlot,
    stop: Arc<AtomicBool>,
    input_tx: Sender<InputFrame>,
    clip_in: Receiver<String>,
) -> Result<()> {
    let first = match wait_for_first_frame(&frames, &stop) {
        Some(f) => f,
        None => return Ok(()), // stopped before the first frame arrived
    };

    // Compute the scale from the device's intrinsic size (long and short sides)
    // so it's the same whatever orientation we launch in. A landscape-first launch
    // must size the same as portrait-then-landscape.
    let (sw, sh) = screen_visible_size();
    let (sw, sh) = (sw as f32, sh as f32);
    let long = first.width.max(first.height).max(1) as f32;
    let short = first.width.min(first.height).max(1) as f32;
    let display_scale = ((sh * 0.92) / long).min((sw * 0.92) / short);
    // Size the first window exactly as a rotation to this shape would.
    let (win_w, win_h) = scaled_fit(first.width, first.height, display_scale, sidebar::WIDTH);
    let mut window = open_window(title, win_w, win_h)?;
    let clip = Arc::new(Mutex::new(ClipState::default()));
    install_key_monitor(input_tx.clone(), clip.clone());
    // Must be installed before the loop runs so the first tap is captured too.
    install_click_monitor();
    attach_text_input(&mut window, &input_tx);

    let mut current = first;
    let mut last_dims = (current.width, current.height);
    let mut input = InputState::default();
    let mut combined: Vec<u32> = Vec::new();
    let mut last_clip_poll = Instant::now();
    // The device sends ~43-45 fps, so the window loop re-renders only when the
    // picture, the window size, or the sidebar highlight actually changes.
    // `window.update()` keeps the event loop alive (and paced at 60 fps) on the
    // frames where there is nothing new to present.
    let mut dirty = true;
    let mut last_size = window.get_size();
    let mut last_sidebar = None;
    let mut resizer = Resizer::new();
    // What the content scaler wrote last frame, so the letterbox can be cleared
    // selectively instead of zeroing the whole buffer.
    let mut letterbox: Option<(usize, usize, usize)> = None;
    let resizer_opts = fast_resize_options();
    let mut scale_scratch: Vec<u32> = Vec::new();
    while window.is_open() && !stop.load(Ordering::Relaxed) {
        // Take the newest decoded frame, dropping any older one.
        if let Some(decoded) = frames.lock().unwrap().take() {
            current = decoded;
            dirty = true;
        }

        // If the frame's shape flipped the phone rotated. Reopen the window at the
        // new size, keeping its place. minifb won't track a programmatic resize, so
        // recreating it is the reliable way to follow the rotation.
        if (current.width, current.height) != last_dims {
            last_dims = (current.width, current.height);
            let (nw, nh) = scaled_fit(current.width, current.height, display_scale, sidebar::WIDTH);
            let pos = window.get_position();
            if let Ok(mut w) = open_window(title, nw, nh) {
                w.set_position(pos.0, pos.1);
                attach_text_input(&mut w, &input_tx);
                window = w;
                last_size = window.get_size();
                dirty = true;
            }
        }

        // Window points: the sidebar is a fixed-width strip on the right, the
        // device frame and touch mapping get whatever's left.
        let (gw, gh) = window.get_size();
        if (gw, gh) != last_size {
            last_size = (gw, gh);
            dirty = true;
        }
        let content_w = gw.saturating_sub(sidebar::WIDTH).max(1);

        let input_ctx = InputCtx {
            content_w,
            win_h: gh,
            tx: &input_tx,
            clip: &clip,
        };
        pump_input(&window, &current, &mut input, &input_ctx);
        #[cfg(not(target_os = "macos"))]
        pump_keys(&window, &input_tx, &clip);
        if input.sidebar_down != last_sidebar {
            last_sidebar = input.sidebar_down;
            dirty = true;
        }

        if dirty {
            // Render a window-sized, letterboxed buffer at the backing (retina)
            // resolution for minifb to blit 1:1. Both axes are capped together so a
            // huge window keeps its aspect (and per-frame cost bounded) under Stretch.
            // Content and sidebar are written directly into one shared buffer, side
            // by side, instead of composing separate buffers and copying them
            // together every frame.
            let bs = backing_scale(&window);
            let ow = (content_w as f32 * bs).max(1.0);
            let oh = (gh as f32 * bs).max(1.0);
            let down = (2600.0 / (ow + sidebar::WIDTH as f32 * bs))
                .min(2600.0 / oh)
                .min(1.0);
            let content_px = ((ow * down) as usize).max(1);
            let total_h = ((oh * down) as usize).max(1);
            let sb_px = ((sidebar::WIDTH as f32 * bs * down).round() as usize).max(1);
            let stride = content_px + sb_px;

            // Resize only when the geometry changed. clear() followed by resize()
            // zeroed the entire buffer every frame (several MB at retina size) and
            // then the scaler wrote over it, which the profile showed as a large
            // bzero.
            let needed = stride * total_h;
            if combined.len() != needed {
                combined.resize(needed, 0);
                letterbox = None; // a fresh buffer has nothing showing through
            }
            if let Some((px, dw, dh)) = letterbox {
                // Bars and margins the scaler won't touch this time. Reused buffer,
                // so a frame with a different aspect (rotation, another device)
                // would otherwise leave the previous picture visible there.
                clear_letterbox(&mut combined, stride, px, dw, dh);
            }
            if !scale_frame_fast(
                &current,
                content_px,
                total_h,
                stride,
                &mut combined,
                &mut resizer,
                &resizer_opts,
                &mut scale_scratch,
            ) {
                scale_frame(&current, content_px, total_h, stride, &mut combined);
            }
            letterbox = Some((content_px, current.width, current.height));
            sidebar::draw_into(
                &mut combined,
                stride,
                content_px,
                sb_px,
                total_h,
                input.sidebar_down,
            );

            window
                .update_with_buffer(&combined, stride, total_h)
                .context("failed to present a frame")?;
            dirty = false;
        } else {
            // No new picture: keep processing window events and pacing without
            // re-scaling/re-uploading the same frame.
            window.update();
        }

        // Push Mac clipboard changes to the device (rate-limited).
        if last_clip_poll.elapsed() >= Duration::from_millis(300) {
            last_clip_poll = Instant::now();
            poll_clipboard(&input_tx, &clip);
        }
        // Apply iPhone to Mac clipboard changes here on the main thread.
        while let Ok(text) = clip_in.try_recv() {
            apply_remote_clipboard(&text, &clip);
        }
    }

    stop.store(true, Ordering::Relaxed);
    Ok(())
}

#[cfg(not(target_os = "macos"))]
pub fn run_window(
    title: &str,
    frames: FrameSlot,
    stop: Arc<AtomicBool>,
    input_tx: Sender<InputFrame>,
    clip_in: Receiver<String>,
) -> Result<()> {
    run_window_software(title, frames, stop, input_tx, clip_in)
}

#[derive(Default)]
struct InputState {
    touching: bool,
    last: (f32, f32),
    /// Index of the sidebar button the press started on, while still held.
    sidebar_down: Option<usize>,
}

/// Per-frame input collaborators, bundled so `pump_input` and its helpers
/// stay under the 4-parameter line instead of threading five separate
/// references through each call.
struct InputCtx<'a> {
    /// Window points excluding the sidebar; touch coordinates are mapped
    /// against this so the button panel never counts as part of the device
    /// screen.
    content_w: usize,
    win_h: usize,
    tx: &'a Sender<InputFrame>,
    clip: &'a Arc<Mutex<ClipState>>,
}

/// Turn this frame's mouse state into touch messages, or, for a press that
/// starts in the sidebar strip, a button action. Keyboard shortcuts are
/// handled separately by the event monitor.
fn pump_input(window: &Window, frame: &DecodedFrame, state: &mut InputState, ctx: &InputCtx) {
    // macOS delivers real edges through the click monitor, so a tap shorter than
    // a frame is still a tap. Everywhere else the polled button state is all
    // minifb gives us, and holding still works there.
    #[cfg(target_os = "macos")]
    {
        let queue = click_queue();
        let events = queue.drain();
        if !events.is_empty() {
            for event in events {
                match event {
                    ClickEvent::Down(x, y) => begin_press((x, y), frame, state, ctx),
                    ClickEvent::Up(x, y) => end_press((x, y), state, ctx),
                }
            }
            // The edges are the whole story for this frame: never also fall
            // through to the polled path below, or a press would be reported
            // twice (once from the edge, once from the sample). Moves during a
            // drag arrive on later frames, where the queue is empty.
            return;
        }
    }

    let down = window.get_mouse_down(MouseButton::Left);

    if !down {
        if state.touching {
            // Button released: always lift, using the last known position, even if
            // the cursor is now outside the window (a fast swipe can release out
            // there). Skip this and a phantom finger stays down on the device,
            // which then ignores every later touch until something resets it.
            send_touch(ctx.tx, TouchPhase::Up, state.last.0, state.last.1);
            state.touching = false;
        }
        state.sidebar_down = None;
        return;
    }

    let Some(pos) = window.get_mouse_pos(MouseMode::Clamp) else {
        return;
    };

    if state.touching {
        let (nx, ny) = map_to_norm(
            pos.0,
            pos.1,
            ctx.content_w,
            ctx.win_h,
            frame.width,
            frame.height,
        );
        if (nx - state.last.0).abs() > 0.001 || (ny - state.last.1).abs() > 0.001 {
            // Only emit a move when the position actually changes.
            send_touch(ctx.tx, TouchPhase::Move, nx, ny);
        }
        state.last = (nx, ny);
        return;
    }

    if state.sidebar_down.is_some() {
        return; // press started on a button; ignore drag until release
    }

    handle_fresh_press(pos, frame, state, ctx);
}

/// Finish the current press: lift the finger, or release a sidebar button.
///
/// Always uses the last known position so a release outside the window still
/// closes the stroke.
#[cfg(target_os = "macos")]
fn end_press(_pos: (f32, f32), state: &mut InputState, ctx: &InputCtx) {
    if state.touching {
        send_touch(ctx.tx, TouchPhase::Up, state.last.0, state.last.1);
        state.touching = false;
    }
    state.sidebar_down = None;
}

/// Start a press at `pos`: a touch-down on the screen, or a sidebar action.
#[cfg(target_os = "macos")]
fn begin_press(pos: (f32, f32), frame: &DecodedFrame, state: &mut InputState, ctx: &InputCtx) {
    handle_fresh_press(pos, frame, state, ctx);
}

/// A press that wasn't already tracked as a touch or a held button: route it
/// to a touch-down or a sidebar button depending on where it landed.
/// Block until the network thread has produced a frame (or the run was stopped).
///
/// The window cannot be sized before it knows the picture's shape, so this is the
/// same wait the bytes path does, just on the other slot.
#[cfg(target_os = "macos")]
fn wait_for_first_surface(frames: &SurfaceSlot, stop: &Arc<AtomicBool>) -> Option<SurfaceFrame> {
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        if let Some(f) = frames.lock().unwrap().take() {
            return Some(f);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    None
}

/// Drive touch input from the same polled state the minifb path uses, against a
/// picture whose pixels live on the GPU.
#[cfg(target_os = "macos")]
fn pump_input_surface(
    window: &Window,
    dims: (usize, usize),
    turns: u8,
    state: &mut InputState,
    ctx: &InputCtx,
    _pos_hint: (f32, f32),
) {
    // Rotation is applied by the renderer, so the touchable shape is the picture's
    // shape with the same quarter turns applied. Mismatching them would put every
    // touch a quarter turn away from where the user pressed.
    let shown = if turns % 2 == 1 {
        (dims.1, dims.0)
    } else {
        dims
    };

    // Edge queue first: a tap that begins and ends inside one frame is invisible to
    // the polled state (see ClickQueue).
    #[cfg(target_os = "macos")]
    {
        let queue = click_queue();
        let events = queue.drain();
        if !events.is_empty() {
            for event in events {
                match event {
                    ClickEvent::Down(x, y) => handle_fresh_press_dims((x, y), shown, state, ctx),
                    ClickEvent::Up(_, _) => end_press_dims(state, ctx),
                }
            }
            return;
        }
    }

    let down = window.get_mouse_down(MouseButton::Left);
    if !down {
        if state.touching {
            send_touch(ctx.tx, TouchPhase::Up, state.last.0, state.last.1);
            state.touching = false;
        }
        state.sidebar_down = None;
        return;
    }
    let Some(pos) = window.get_mouse_pos(MouseMode::Clamp) else {
        return;
    };
    if state.touching {
        let (nx, ny) = map_to_norm(pos.0, pos.1, ctx.content_w, ctx.win_h, shown.0, shown.1);
        if (nx - state.last.0).abs() > 0.001 || (ny - state.last.1).abs() > 0.001 {
            send_touch(ctx.tx, TouchPhase::Move, nx, ny);
        }
        state.last = (nx, ny);
        return;
    }
    if state.sidebar_down.is_some() {
        return;
    }
    handle_fresh_press_dims(pos, shown, state, ctx);
}

/// Finish a press on the surface path.
#[cfg(target_os = "macos")]
fn end_press_dims(state: &mut InputState, ctx: &InputCtx) {
    if state.touching {
        send_touch(ctx.tx, TouchPhase::Up, state.last.0, state.last.1);
        state.touching = false;
    }
    state.sidebar_down = None;
}

/// A press on the minifb pixel path.
fn handle_fresh_press(
    pos: (f32, f32),
    frame: &DecodedFrame,
    state: &mut InputState,
    ctx: &InputCtx,
) {
    handle_fresh_press_dims(pos, (frame.width, frame.height), state, ctx);
}

/// Input for the surface path, where the picture's dimensions are known but its
/// pixels are not (they are on the GPU). Touch mapping only ever needed the shape,
/// so this is the same logic with the frame replaced by a width and height.
#[cfg(target_os = "macos")]
fn handle_fresh_press_dims(
    pos: (f32, f32),
    dims: (usize, usize),
    state: &mut InputState,
    ctx: &InputCtx,
) {
    let (mx, my) = pos;
    if (mx as usize) < ctx.content_w {
        let (nx, ny) = map_to_norm(mx, my, ctx.content_w, ctx.win_h, dims.0, dims.1);
        send_touch(ctx.tx, TouchPhase::Down, nx, ny);
        state.touching = true;
        state.last = (nx, ny);
    } else if let Some(idx) = sidebar::hit_test(mx - ctx.content_w as f32, my, ctx.win_h as f32) {
        state.sidebar_down = Some(idx);
        dispatch_sidebar_action(ctx.tx, ctx.clip, sidebar::BUTTONS[idx]);
    }
}

fn send_touch(tx: &Sender<InputFrame>, phase: TouchPhase, x: f32, y: f32) {
    // Under --debug this is the quickest way to tell a lost click (no DOWN at
    // all) from a mis-mapped one (DOWN at the wrong coordinates).
    crate::debug!("touch {:?} at {:.3}, {:.3}", phase, x, y);
    let _ = tx.send(InputFrame::new(
        MessageType::InputTouch,
        protocol::encode_touch(phase, 0, x, y),
    ));
}

fn wait_for_first_frame(frames: &FrameSlot, stop: &Arc<AtomicBool>) -> Option<DecodedFrame> {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !stop.load(Ordering::Relaxed) && Instant::now() < deadline {
        if let Some(decoded) = frames.lock().unwrap().take() {
            return Some(decoded);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Applying the queue exactly once per frame is what makes a tap one DOWN
    /// and one UP. If the polled fallback ran on the same frame the touch would
    /// be reported twice, which shows up on the device as a double tap.
    #[cfg(target_os = "macos")]
    #[test]
    fn tap_events_are_not_replayed() {
        let queue = ClickQueue::default();
        queue.push(ClickEvent::Down(1.0, 2.0));
        queue.push(ClickEvent::Up(1.0, 2.0));
        assert_eq!(queue.drain().len(), 2);
        assert!(queue.drain().is_empty());

        queue.push(ClickEvent::Down(3.0, 4.0));
        queue.push(ClickEvent::Up(3.0, 4.0));
        assert_eq!(queue.drain().len(), 2);
    }

    /// The bug this guards: minifb drains every pending event inside one
    /// `update()`, so a quick tap leaves the polled button at "up" and the whole
    /// click vanishes. The queue has to hand over both edges in order instead.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_sub_frame_tap_yields_both_edges() {
        let queue = ClickQueue::default();
        queue.push(ClickEvent::Down(10.0, 20.0));
        queue.push(ClickEvent::Up(10.0, 20.0));

        let events = queue.drain();
        assert_eq!(
            events.len(),
            2,
            "a tap shorter than a frame must not be lost"
        );
        assert!(matches!(events[0], ClickEvent::Down(x, y) if x == 10.0 && y == 20.0));
        assert!(matches!(events[1], ClickEvent::Up(..)));
        assert!(
            queue.drain().is_empty(),
            "draining must not replay the same tap"
        );
    }

    #[test]
    fn fast_scaler_fills_content_and_leaves_letterbox_clear() {
        // 4x2 solid source in an 8x8 content area: scale = 2, so the image is
        // 8x4 and sits in rows 2..6. Column 8..10 is the sidebar budget.
        let src = DecodedFrame {
            buf: vec![0x0011_2233; 4 * 2],
            width: 4,
            height: 2,
        };
        let mut dst = vec![0u32; 10 * 8];
        let mut resizer = Resizer::new();
        let opts = fast_resize_options();
        let mut scratch = Vec::new();

        assert!(scale_frame_fast(
            &src,
            8,
            8,
            10,
            &mut dst,
            &mut resizer,
            &opts,
            &mut scratch,
        ));

        for y in 0..8 {
            for x in 0..10 {
                let px = dst[y * 10 + x];
                if (2..6).contains(&y) && x < 8 {
                    assert_eq!(px & 0x00FF_FFFF, 0x0011_2233, "content pixel at {x},{y}");
                } else {
                    assert_eq!(px, 0, "letterbox/sidebar pixel at {x},{y}");
                }
            }
        }
    }
}
