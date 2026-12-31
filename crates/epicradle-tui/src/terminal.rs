//! Typed terminal protocol helpers (DECSET 2026 sync, Kitty keyboard, full SGR + hover mouse,
//! `FocusTracking`, `GraphemeClustering`, OSC 8 hyperlinks, OSC 9/9;4) and dual-mode terminal controller.

use epicradle_types::sync::lock;
use std::io::{self, Write};
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::Duration;

use ratatui::backend::ClearType;
use ratatui::buffer::{Buffer, CellDiffOption};
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::{Terminal, TerminalOptions, Viewport};
use ratatui_termina::TerminaBackend;
use ratatui_termina::termina::escape::csi::{self, Csi};
use ratatui_termina::termina::{
    Event, EventReader, OneBased, PlatformHandle, PlatformTerminal, Terminal as TerminaTrait,
    WindowSize,
};

use crate::app::UiMode;

/// Raw inline viewport height anchored at the bottom of the terminal.
pub const RAW_VIEWPORT_HEIGHT: u16 = 8;

macro_rules! decset {
    ($mode:ident) => {{
        let mode = csi::DecPrivateMode::Code(csi::DecPrivateModeCode::$mode);
        Csi::Mode(csi::Mode::SetDecPrivateMode(mode))
    }};
}

macro_rules! decreset {
    ($mode:ident) => {{
        let mode = csi::DecPrivateMode::Code(csi::DecPrivateModeCode::$mode);
        Csi::Mode(csi::Mode::ResetDecPrivateMode(mode))
    }};
}

/// Shared handle to a single [`PlatformTerminal`] so switching between `Viewport::Fullscreen`
/// (Workspace) and `Viewport::Inline` (Raw) never drops the underlying TTY or resets raw mode.
#[derive(Clone)]
pub struct SharedTerminal {
    raw: Arc<Mutex<PlatformTerminal>>,
    reports: Arc<OnceLock<Mutex<mpsc::Receiver<Event>>>>,
}

const CURSOR_TIMEOUT: Duration = Duration::from_millis(250);

pub(crate) fn is_cursor_report(event: &Event) -> bool {
    matches!(
        event,
        Event::Csi(Csi::Cursor(csi::Cursor::ActivePositionReport { .. }))
    )
}

impl SharedTerminal {
    fn raw(&self) -> io::Result<std::sync::MutexGuard<'_, PlatformTerminal>> {
        self.raw
            .lock()
            .map_err(|_| io::Error::other("terminal mutex poisoned"))
    }

    // A late report from a timed-out query must not position a subsequent viewport.
    fn discard_old_report(&self) {
        if let Some(reports) = self.reports.get() {
            let _ = lock(reports).try_recv();
        }
    }
}

impl Write for SharedTerminal {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.raw()?.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.raw()?.flush()
    }
}

impl TerminaTrait for SharedTerminal {
    fn enter_raw_mode(&mut self) -> io::Result<()> {
        self.raw()?.enter_raw_mode()
    }

    fn enter_cooked_mode(&mut self) -> io::Result<()> {
        self.raw()?.enter_cooked_mode()
    }

    fn get_dimensions(&self) -> io::Result<WindowSize> {
        self.raw()?.get_dimensions()
    }

    fn event_reader(&self) -> EventReader {
        lock(&self.raw).event_reader()
    }

    fn poll<F: Fn(&Event) -> bool>(
        &self,
        filter: F,
        timeout: Option<Duration>,
    ) -> io::Result<bool> {
        self.raw()?.poll(filter, timeout)
    }

    fn read<F: Fn(&Event) -> bool>(&self, filter: F) -> io::Result<Event> {
        // Ratatui asks for the cursor when creating or resizing an inline viewport.
        // After startup the input thread owns the blocking Termina reader, including
        // its shared lock. Never try to read a second time from a clone here.
        if let Some(reports) = self.reports.get() {
            if let Ok(event) = lock(reports).recv_timeout(CURSOR_TIMEOUT)
                && filter(&event)
            {
                return Ok(event);
            }
        } else {
            // Direct --raw startup runs before the input thread exists.
            let reader = self.event_reader();
            if reader.poll(Some(CURSOR_TIMEOUT), &filter)? {
                return reader.read(filter);
            }
        }

        // Some terminals do not answer DSR. Establish a known position so that
        // Ratatui can scroll to make room without overwriting earlier output.
        let line = OneBased::from_zero_based(self.get_dimensions()?.rows.saturating_sub(1));
        let col = OneBased::from_zero_based(0);
        let report = Event::Csi(Csi::Cursor(csi::Cursor::ActivePositionReport { line, col }));
        if !filter(&report) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "no terminal response",
            ));
        }
        let mut raw = self.raw()?;
        write!(raw, "{}", Csi::Cursor(csi::Cursor::Position { line, col }))?;
        raw.flush()?;
        Ok(report)
    }

    fn set_panic_hook(&mut self, f: impl Fn(&mut PlatformHandle) + Send + Sync + 'static) {
        if let Ok(mut guard) = self.raw.lock() {
            guard.set_panic_hook(f);
        }
    }
}

/// Typed & standards-compliant terminal escape sequence emitters.
pub struct TerminalProtocol;

impl TerminalProtocol {
    /// Begins a DECSET 2026 synchronized frame update.
    pub fn begin_sync_update<W: Write>(w: &mut W) -> io::Result<()> {
        write!(w, "{}", decset!(SynchronizedOutput))
    }

    /// Ends a DECSET 2026 synchronized frame update.
    pub fn end_sync_update<W: Write>(w: &mut W) -> io::Result<()> {
        write!(w, "{}", decreset!(SynchronizedOutput))
    }

    /// Pushes Kitty keyboard protocol progressive enhancement flags (`disambiguate`).
    pub fn push_kitty_keyboard<W: Write>(w: &mut W) -> io::Result<()> {
        w.write_all(b"\x1b[>1u")
    }

    /// Pops Kitty keyboard protocol enhancement flags.
    pub fn pop_kitty_keyboard<W: Write>(w: &mut W) -> io::Result<()> {
        w.write_all(b"\x1b[<u")
    }

    /// Enables SGR mouse tracking including hover (`AnyEventMouse`), drags (`ButtonEventMouse`),
    /// clicks (`MouseTracking`), and extended coordinates (`SGRMouse`).
    pub fn enable_sgr_mouse<W: Write>(w: &mut W) -> io::Result<()> {
        write!(
            w,
            "{}{}{}{}",
            decset!(MouseTracking),
            decset!(ButtonEventMouse),
            decset!(AnyEventMouse),
            decset!(SGRMouse)
        )
    }

    /// Disables all mouse tracking so native terminal scrollback & selection work unhindered.
    pub fn disable_sgr_mouse<W: Write>(w: &mut W) -> io::Result<()> {
        write!(
            w,
            "{}{}{}{}",
            decreset!(SGRMouse),
            decreset!(AnyEventMouse),
            decreset!(ButtonEventMouse),
            decreset!(MouseTracking)
        )
    }

    /// Emits an OSC 9;4 native terminal progress bar (`state`: 0=clear, 1=normal, 2=error, 3=indeterminate).
    pub fn set_progress<W: Write>(w: &mut W, state: u8, percent: u8) -> io::Result<()> {
        write!(w, "\x1b]9;4;{state};{}\x07", percent.min(100))
    }

    /// Emits an OSC 9 terminal desktop notification (for unfocused approvals/completion).
    ///
    /// The message often quotes model or repository text, so control characters are dropped:
    /// a BEL or ESC would end the OSC early and let the rest run as terminal escapes (OSC 52
    /// clipboard writes, title changes).
    pub fn notify<W: Write>(w: &mut W, message: &str) -> io::Result<()> {
        let clean: String = message
            .chars()
            .filter(|c| !c.is_control())
            .take(240)
            .collect();
        write!(w, "\x1b]9;{clean}\x07")
    }

    /// Writes an OSC 8 clickable hyperlink into a Ratatui [`Buffer`] using `CellDiffOption::ForcedWidth`
    /// so Ratatui's buffer diffing preserves exact column alignment without corruption.
    pub fn write_hyperlink(
        buf: &mut Buffer,
        x: u16,
        y: u16,
        area: Rect,
        label: &str,
        url: &str,
        style: Style,
    ) {
        if y >= area.bottom() || x >= area.right() || label.is_empty() {
            return;
        }
        let available = usize::from(area.right().saturating_sub(x));
        let clipped: String = label.chars().take(available).collect();
        let width_u16 = clipped.chars().count() as u16;
        if width_u16 == 0 {
            return;
        }
        let seq = format!("\x1b]8;;{url}\x07{clipped}\x1b]8;;\x07");
        if let Some(cell) = buf.cell_mut((x, y)) {
            cell.set_symbol(&seq).set_style(style);
            if let Some(nz) = NonZeroU16::new(width_u16) {
                cell.set_diff_option(CellDiffOption::ForcedWidth(nz));
            }
        }
    }

    /// Encodes raw 24-bit RGB pixel data (`3 * width * height` bytes) into a Kitty Graphics
    /// Protocol escape sequence (`APC G a=T,f=24,... ST`) chunked at 4096 base64 bytes.
    pub fn encode_kitty_rgb_image(width: u32, height: u32, rgb: &[u8]) -> String {
        use std::fmt::Write as _;

        if width == 0 || height == 0 || rgb.is_empty() {
            return String::new();
        }
        let b64 = encode_base64(rgb);
        let bytes = b64.as_bytes();
        let mut out = String::new();
        let mut idx = 0usize;
        while idx < bytes.len() {
            let end = (idx + 4096).min(bytes.len());
            let more = u8::from(end < bytes.len());
            let chunk = &b64[idx..end];
            if idx == 0 {
                let _ = write!(
                    out,
                    "\x1b_Ga=T,f=24,s={width},v={height},m={more};{chunk}\x1b\\"
                );
            } else {
                let _ = write!(out, "\x1b_Gm={more};{chunk}\x1b\\");
            }
            idx = end;
        }
        out
    }
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Dual-mode Ratatui + Termina terminal handle supporting instant `Workspace` ↔ `Raw` switching.
pub struct EpiCradleTerminal {
    shared: SharedTerminal,
    terminal: Terminal<TerminaBackend<SharedTerminal>>,
    mode: UiMode,
    guard: Arc<RestoreGuard>,
    keyboard_flags: u8,
}

/// State the panic hook needs to put the terminal back: whether the terminal is still ours,
/// and which screen it is on.
struct RestoreGuard {
    active: AtomicBool,
    raw_mode: AtomicU8,
}

impl RestoreGuard {
    fn new(mode: UiMode) -> Self {
        let guard = Self {
            active: AtomicBool::new(true),
            raw_mode: AtomicU8::new(0),
        };
        guard.set_mode(mode);
        guard
    }

    fn set_mode(&self, mode: UiMode) {
        self.raw_mode
            .store(u8::from(mode == UiMode::Raw), Ordering::Release);
    }

    fn mode(&self) -> UiMode {
        if self.raw_mode.load(Ordering::Acquire) == 1 {
            UiMode::Raw
        } else {
            UiMode::Workspace
        }
    }
}

/// Puts the terminal back on a panic, then runs the hook that was installed before.
///
/// The hook only acts while the terminal is open. After a normal restore it passes the panic
/// straight to the previous hook, so a later panic elsewhere is not affected.
fn install_panic_restore(guard: &Arc<RestoreGuard>, shared: &SharedTerminal) {
    let previous = std::panic::take_hook();
    let guard = Arc::clone(guard);
    let raw = Arc::clone(&shared.raw);
    std::panic::set_hook(Box::new(move |info| {
        if guard.active.swap(false, Ordering::AcqRel) {
            // The panic may have happened while the terminal lock was held. Never wait for it.
            if let Ok(mut terminal) = raw.try_lock() {
                let _ = restore_sequences(&mut *terminal, guard.mode());
                let _ = terminal.enter_cooked_mode();
            } else if let Ok(mut tty) = std::fs::OpenOptions::new().write(true).open("/dev/tty") {
                let _ = restore_sequences(&mut tty, guard.mode());
            }
        }
        previous(info);
    }));
}

/// Writes every step that undoes the terminal modes epiCradle turned on. A failing step does not
/// stop the later ones; the first error is returned at the end.
fn restore_sequences<W: Write>(w: &mut W, mode: UiMode) -> io::Result<()> {
    let mut first_error: Option<io::Error> = None;
    let mut step = |result: io::Result<()>| {
        if let Err(err) = result {
            first_error.get_or_insert(err);
        }
    };
    step(write!(w, "{}", decreset!(SynchronizedOutput)));
    step(TerminalProtocol::disable_sgr_mouse(w));
    step(TerminalProtocol::pop_kitty_keyboard(w));
    step(TerminalProtocol::set_progress(w, 0, 0));
    if mode == UiMode::Workspace {
        step(write!(w, "{}", decreset!(ClearAndEnableAlternateScreen)));
    }
    step(write!(w, "{}", decreset!(FocusTracking)));
    step(write!(w, "{}", decreset!(GraphemeClustering)));
    step(write!(w, "{}", decreset!(BracketedPaste)));
    step(write!(w, "{}", decset!(ShowCursor)));
    step(w.flush());
    first_error.map_or(Ok(()), Err)
}

impl EpiCradleTerminal {
    /// Initializes the terminal in `initial_mode` with raw mode, panic cleanup, Kitty keyboard,
    /// focus tracking, grapheme clustering, and bracketed paste.
    pub fn open(initial_mode: UiMode) -> io::Result<(Self, EventReader)> {
        let raw = PlatformTerminal::new()?;
        let mut shared = SharedTerminal {
            raw: Arc::new(Mutex::new(raw)),
            reports: Arc::default(),
        };
        shared.enter_raw_mode()?;
        let guard = Arc::new(RestoreGuard::new(initial_mode));
        install_panic_restore(&guard, &shared);

        write!(
            shared,
            "{}{}{}",
            decset!(BracketedPaste),
            decset!(FocusTracking),
            decset!(GraphemeClustering)
        )?;

        if initial_mode == UiMode::Workspace {
            // Alternate screen has its own Kitty keyboard stack: enter alt-screen first, then push.
            write!(shared, "{}", decset!(ClearAndEnableAlternateScreen))?;
            TerminalProtocol::push_kitty_keyboard(&mut shared)?;
            TerminalProtocol::enable_sgr_mouse(&mut shared)?;
        } else {
            // Invariant: Raw inline mode keeps SGR mouse OFF so native scrollback/selection works.
            TerminalProtocol::disable_sgr_mouse(&mut shared)?;
            TerminalProtocol::push_kitty_keyboard(&mut shared)?;
        }
        shared.flush()?;

        let events = shared.event_reader();
        let backend = TerminaBackend::new(shared.clone());
        let terminal = build_terminal_for_mode(backend, initial_mode)?;
        Ok((
            Self {
                shared,
                terminal,
                mode: initial_mode,
                keyboard_flags: 1,
                guard,
            },
            events,
        ))
    }

    /// Route cursor replies outside the ordinary input queue, which is drained
    /// by the same task that waits for these replies.
    pub(crate) fn start_cursor_routing(&self) -> mpsc::SyncSender<Event> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.shared
            .reports
            .set(Mutex::new(rx))
            .expect("one input reader per terminal");
        tx
    }

    /// Only called in response to an explicit copy gesture.
    pub fn copy_text(&mut self, text: &str) -> io::Result<&'static str> {
        #[cfg(target_os = "macos")]
        if std::env::var_os("SSH_CONNECTION").is_none() {
            use std::process::Stdio;
            let mut child = epicradle_types::process::std_command("/usr/bin/pbcopy")
                .stdin(Stdio::piped())
                .spawn()?;
            let result = child
                .stdin
                .take()
                .expect("piped stdin")
                .write_all(text.as_bytes());
            let status = child.wait()?;
            result?;
            if status.success() {
                return Ok("Copied to clipboard");
            }
        }
        write!(
            self.shared,
            "\x1b]52;c;{}\x07",
            encode_base64(text.as_bytes())
        )?;
        self.shared.flush()?;
        Ok("Copy sent to terminal · requires OSC 52 clipboard support")
    }

    /// Returns the active UI mode.
    pub const fn mode(&self) -> UiMode {
        self.mode
    }

    /// Returns the current terminal width in columns (defaulting to 80 if unavailable).
    pub fn width(&self) -> u16 {
        self.terminal.size().map_or(80, |s| s.width)
    }

    /// Change the active Kitty stack entry without pushing another one.
    pub(crate) fn voice_keyboard(
        &mut self,
        key: epicradle_types::config::VoiceKey,
    ) -> io::Result<()> {
        use epicradle_types::config::VoiceKey;
        let flags = match key {
            VoiceKey::CtrlV => 1,
            // Both printable Space repeats and modifier releases require all keys.
            VoiceKey::Space | VoiceKey::RightAlt => 1 | 2 | 4 | 8,
        };
        if flags != self.keyboard_flags {
            write!(self.shared, "\x1b[={flags}u")?;
            self.shared.flush()?;
            self.keyboard_flags = flags;
        }
        Ok(())
    }

    /// Switches seamlessly between `UiMode::Workspace` and `UiMode::Raw`.
    pub fn set_mode(&mut self, target: UiMode) -> io::Result<()> {
        if self.mode == target {
            return Ok(());
        }
        // Pop Kitty stack on the departing screen before switching, then push on the target screen.
        TerminalProtocol::pop_kitty_keyboard(&mut self.shared)?;
        match target {
            UiMode::Workspace => {
                write!(self.shared, "{}", decset!(ClearAndEnableAlternateScreen))?;
                TerminalProtocol::enable_sgr_mouse(&mut self.shared)?;
            }
            UiMode::Raw => {
                TerminalProtocol::disable_sgr_mouse(&mut self.shared)?;
                write!(self.shared, "{}", decreset!(ClearAndEnableAlternateScreen))?;
            }
        }
        TerminalProtocol::push_kitty_keyboard(&mut self.shared)?;
        self.keyboard_flags = 1;
        self.shared.flush()?;
        self.shared.discard_old_report();
        self.terminal = build_terminal_for_mode(TerminaBackend::new(self.shared.clone()), target)?;
        self.mode = target;
        self.guard.set_mode(target);
        Ok(())
    }

    /// Triggers Ratatui buffer resize synchronization after `WindowResized`.
    pub fn autoresize(&mut self) -> io::Result<()> {
        self.shared.discard_old_report();
        self.terminal.autoresize()
    }

    /// Resize the raw composer without leaving raw mode or clearing scrollback.
    pub fn set_inline_height(&mut self, height: u16) -> io::Result<()> {
        if self.mode == UiMode::Raw {
            // Inline height is fixed at construction. Clear only the old composer
            // and anchor its replacement at the same row on the shared TTY.
            let origin = self.terminal.get_frame().area().as_position();
            self.terminal.set_cursor_position(origin)?;
            ratatui::backend::Backend::clear_region(
                self.terminal.backend_mut(),
                ClearType::AfterCursor,
            )?;
            self.shared.discard_old_report();
            self.terminal = Terminal::with_options(
                TerminaBackend::new(self.shared.clone()),
                TerminalOptions {
                    viewport: Viewport::Inline(height.clamp(6, 14)),
                },
            )?;
        }
        Ok(())
    }

    /// Draws one synchronized frame (`DECSET 2026`) using `render_fn`.
    pub fn draw<F>(&mut self, render_fn: F) -> io::Result<()>
    where
        F: FnOnce(&mut ratatui::Frame<'_>),
    {
        if self.mode == UiMode::Raw {
            // draw() also performs an implicit autoresize.
            self.shared.discard_old_report();
        }
        TerminalProtocol::begin_sync_update(self.terminal.backend_mut())?;
        let res = self.terminal.draw(render_fn).map(|_| ());
        let end_res = TerminalProtocol::end_sync_update(self.terminal.backend_mut());
        let flush_res = self.terminal.backend_mut().flush();
        res?;
        end_res?;
        flush_res
    }

    /// Pushes `height` rendered lines above the raw inline viewport via `ScrollByRegion`.
    pub fn insert_before<F>(&mut self, height: u16, draw_fn: F) -> io::Result<()>
    where
        F: FnOnce(&mut Buffer),
    {
        if self.mode == UiMode::Raw && height > 0 {
            self.terminal.insert_before(height, draw_fn)?;
        }
        Ok(())
    }

    /// Updates the terminal's OSC 9;4 progress indicator.
    pub fn set_progress(&mut self, state: u8, percent: u8) -> io::Result<()> {
        TerminalProtocol::set_progress(&mut self.shared, state, percent)?;
        self.shared.flush()
    }

    /// Sends an OSC 9 desktop notification.
    pub fn notify(&mut self, message: &str) -> io::Result<()> {
        TerminalProtocol::notify(&mut self.shared, message)?;
        self.shared.flush()
    }

    /// Restores terminal modes on shutdown. Every step is attempted even if an earlier one
    /// fails (for example when the terminal is already gone after a hangup); the first error
    /// is returned.
    pub fn restore(&mut self) -> io::Result<()> {
        // From here a panic must not touch the terminal again.
        self.guard.active.store(false, Ordering::Release);
        let sequences = restore_sequences(&mut self.shared, self.mode);
        let cooked = self.shared.enter_cooked_mode();
        sequences.and(cooked)
    }
}

fn build_terminal_for_mode(
    backend: TerminaBackend<SharedTerminal>,
    mode: UiMode,
) -> io::Result<Terminal<TerminaBackend<SharedTerminal>>> {
    let viewport = match mode {
        UiMode::Raw => Viewport::Inline(RAW_VIEWPORT_HEIGHT),
        UiMode::Workspace => Viewport::Fullscreen,
    };
    Terminal::with_options(backend, TerminalOptions { viewport })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fails the first `fail_writes` write calls, then accepts everything.
    struct Flaky {
        fail_writes: usize,
        out: Vec<u8>,
    }

    impl Write for Flaky {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.fail_writes > 0 {
                self.fail_writes -= 1;
                return Err(io::Error::other("write failed"));
            }
            self.out.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn restore_attempts_every_step_after_a_failure() {
        let mut w = Flaky {
            fail_writes: 2,
            out: Vec::new(),
        };
        let result = restore_sequences(&mut w, UiMode::Workspace);
        assert!(result.is_err(), "the first error is reported");
        let text = String::from_utf8_lossy(&w.out);
        // Later steps still ran: alternate screen left, cursor shown.
        assert!(text.contains("\x1b[?1049l"), "{text:?}");
        assert!(text.contains("\x1b[?25h"), "{text:?}");
    }

    #[test]
    fn raw_mode_restore_keeps_the_scrollback_screen() {
        let mut w = Flaky {
            fail_writes: 0,
            out: Vec::new(),
        };
        restore_sequences(&mut w, UiMode::Raw).unwrap();
        let text = String::from_utf8_lossy(&w.out);
        assert!(!text.contains("\x1b[?1049l"));
        assert!(text.contains("\x1b[?25h"));
    }
}
