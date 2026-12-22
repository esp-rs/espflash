//! Serial monitor utility
//!
//! While simple, this serial monitor does provide some nice features such as:
//!
//! - Keyboard shortcut for resetting the device (Ctrl-R)
//! - Decoding of function addresses in serial output
//!
//! While some serial monitors buffer output until a newline is encountered,
//! that is not the case here. With other monitors the output of a `print!()`
//! call are not displayed until `println!()` is subsequently called, where as
//! in our monitor the output is displayed immediately upon reading.

use std::{
    io::{self, ErrorKind, Read, Write, stdout},
    thread::sleep,
    time::{Duration, Instant},
};

use crossterm::{
    event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, poll, read},
    terminal::{disable_raw_mode, enable_raw_mode},
};
use download_mode::DownloadModeDetector;
use external_processors::ExternalProcessors;
use log::{debug, error, warn};
use miette::{IntoDiagnostic, Result};
#[cfg(feature = "serialport")]
use serialport::{FlowControl, SerialPort};
use strum::{Display, EnumIter, EnumString, VariantNames};

use crate::{
    cli::{
        MonitorConfigArgs,
        monitor::parser::{InputParser, ResolvingPrinter},
    },
    connection::{Port, USB_SERIAL_JTAG_PID, reset::reset_after_flash},
    image_format::Metadata,
};

pub mod external_processors;
pub mod parser;

mod cfi_unwind;
mod download_mode;
mod line_endings;
mod stack_dump;
mod symbols;

/// Which unwind tables of the ELF file(s) to decode stack dumps with.
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Display, EnumIter, EnumString, VariantNames,
)]
#[non_exhaustive]
#[strum(serialize_all = "kebab-case")]
pub enum UnwindTables {
    /// `.debug_frame` (emitted along with debug info), falling back to
    /// `.eh_frame` (emitted instead when building with `-C
    /// force-unwind-tables`)
    #[default]
    Auto,
    /// `.debug_frame` only
    DebugFrame,
    /// `.eh_frame` only
    EhFrame,
}

/// Log format to use when parsing incoming data.
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Display, EnumIter, EnumString, VariantNames)]
#[non_exhaustive]
#[strum(serialize_all = "lowercase")]
pub enum LogFormat {
    /// defmt
    Defmt,
    /// serial
    Serial,
}

/// Type that ensures that raw mode is disabled when dropped.
struct RawModeGuard;

impl RawModeGuard {
    /// Enable raw mode and return a guard that will disable it when dropped.
    pub fn new() -> Result<Self> {
        enable_raw_mode().into_diagnostic()?;
        Ok(RawModeGuard)
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        if let Err(e) = disable_raw_mode() {
            error!("Failed to disable raw_mode: {e:#}")
        }
    }
}

/// Returns whether the monitor reads keys from the terminal.
///
/// With `--non-interactive`, only when espflash is in the foreground of a
/// terminal on stdin. Elsewhere nobody types, and raw mode would stop a
/// background process (`SIGTTOU`).
fn reads_keys(non_interactive: bool) -> bool {
    !non_interactive || stdin_is_foreground_terminal()
}

/// Returns whether stdin is a terminal and espflash is in its foreground.
#[cfg(unix)]
fn stdin_is_foreground_terminal() -> bool {
    // `tcgetpgrp` gives -1 when stdin is not a terminal. Both calls only pass
    // integers, so they are safe.
    unsafe { libc::tcgetpgrp(libc::STDIN_FILENO) == libc::getpgrp() }
}

/// Returns whether stdin is a terminal.
#[cfg(not(unix))]
fn stdin_is_foreground_terminal() -> bool {
    use std::io::IsTerminal;

    io::stdin().is_terminal()
}

/// Open a serial monitor on the given serial port, using the given input
/// parser.
pub fn monitor(
    mut serial: Port,
    elfs: Vec<&[u8]>,
    pid: u16,
    monitor_args: MonitorConfigArgs,
    non_interactive: bool,
) -> miette::Result<()> {
    if !non_interactive {
        println!("Commands:");
        println!("    CTRL+R    Reset chip");
        println!("    CTRL+C    Exit");
        println!();
    } else if !monitor_args.no_reset {
        reset_after_flash(&mut serial, pid).into_diagnostic()?;
    }

    let baud = monitor_args.monitor_baud;
    debug!("Opening serial monitor with baudrate: {baud}");

    // Explicitly set the baud rate when starting the serial monitor, to allow
    // using different rates for flashing.
    if let Err(e) = serial
        .set_baud_rate(baud)
        .and_then(|()| serial.set_timeout(Duration::from_millis(5)))
    {
        // The device may already have disconnected, e.g. because a watchdog
        // reset re-enumerates its native USB port. A disconnected port fails
        // every request, and reopening it, which also configures it, waits for
        // it to reappear. Any other error, e.g. a baud rate the driver
        // rejects, would fail the same way on every reopen.
        let port_name = match serial.name() {
            Some(port_name) if is_disconnecting(&serial) => port_name,
            _ => return Err(e).into_diagnostic(),
        };
        debug!("Failed to configure serial port {port_name}: {e}");
        drop(serial);
        serial = match reopen(&port_name, baud, non_interactive)? {
            Some(serial) => serial,
            None => return Ok(()),
        };
    }

    let read_keys = reads_keys(non_interactive);
    // We are in raw mode until `_raw_mode` is dropped (ie. this function
    // returns).
    let _raw_mode = read_keys.then(RawModeGuard::new);

    let firmware_elf = elfs.first().map(|v| &**v);
    let stdout = stdout();
    let mut stdout = if monitor_args.no_addresses {
        ResolvingPrinter::new_no_addresses(firmware_elf, stdout.lock())
    } else {
        ResolvingPrinter::new(
            elfs,
            stdout.lock(),
            monitor_args.all_addresses,
            monitor_args.unwind_tables.unwrap_or_default(),
        )
    };

    let mut parser: Box<dyn InputParser> = match monitor_args
        .log_format
        .unwrap_or_else(|| deduce_log_format(firmware_elf))
    {
        LogFormat::Defmt => Box::new(parser::esp_defmt::EspDefmt::new(
            firmware_elf,
            monitor_args.output_format,
        )?),
        LogFormat::Serial => {
            if monitor_args.output_format.is_some() {
                warn!("Output format specified but log format is serial. Ignoring output format.");
            }
            Box::new(parser::serial::Serial)
        }
    };

    let mut external_processors =
        ExternalProcessors::new(monitor_args.processors, monitor_args.elf)?;

    let mut download_mode = (pid == USB_SERIAL_JTAG_PID).then(DownloadModeDetector::default);

    let mut buff = [0; 1024];
    let mut user_input_handler = read_keys.then(|| InputHandler::new(pid, non_interactive));
    loop {
        let read_count = match serial.read(&mut buff) {
            Ok(count) => count,
            Err(e) if e.kind() == ErrorKind::TimedOut => 0,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            // The device disconnected, e.g. because its USB peripheral was
            // reset.
            Err(e) if e.kind() == ErrorKind::BrokenPipe => {
                let Some(port_name) = serial.name() else {
                    return Err(e).into_diagnostic();
                };
                // Close the port first, so that the device can re-enumerate
                // under the same name.
                drop(serial);
                serial = match reopen(&port_name, baud, non_interactive)? {
                    Some(serial) => serial,
                    None => break,
                };
                continue;
            }
            Err(e) => return Err(e).into_diagnostic(),
        };

        let processed = external_processors.process(&buff[0..read_count]);
        parser.feed(&processed, &mut stdout);

        // Don't forget to flush the writer!
        stdout.flush().ok();

        if let Some(detector) = &mut download_mode
            && detector.feed(&buff[0..read_count])
        {
            warn!(
                "The device booted into download mode. Resets over USB-Serial-JTAG cannot leave it if the boot pin was low at the last power-on or EN reset, e.g. because the BOOT button was held or the device was reset into download mode through its UART port. In that case, press the RESET button or power-cycle the device."
            );
        }

        if let Some(handler) = &mut user_input_handler
            && !handler.handle(&mut serial)?
        {
            break;
        }
    }

    Ok(())
}

/// Whether every request to the port fails within a short grace period.
///
/// On macOS, configuring a disconnecting USB device fails with `EDEVERR`
/// slightly before other requests start failing with `ENXIO`.
fn is_disconnecting(serial: &Port) -> bool {
    let deadline = Instant::now() + Duration::from_millis(500);
    while serial.bytes_to_read().is_ok() {
        if Instant::now() >= deadline {
            return false;
        }
        sleep(Duration::from_millis(10));
    }
    true
}

/// Waits for a disconnected serial port to reappear and reopens it.
///
/// Returns `None` if the user pressed CTRL+C while waiting.
fn reopen(port_name: &str, baud: u32, non_interactive: bool) -> Result<Option<Port>> {
    warn!("Serial port {port_name} disconnected, waiting for it to reappear");
    let read_keys = reads_keys(non_interactive);
    loop {
        let key = if read_keys {
            match key_event() {
                Ok(key) => key,
                Err(_) if non_interactive => None,
                Err(err) => return Err(err).into_diagnostic(),
            }
        } else {
            None
        };
        if let Some(key) = key
            && key.kind == KeyEventKind::Press
            && key.modifiers.contains(KeyModifiers::CONTROL)
            && key.code == KeyCode::Char('c')
        {
            return Ok(None);
        }

        if let Ok(serial) = serialport::new(port_name, baud)
            .flow_control(FlowControl::None)
            .timeout(Duration::from_millis(5))
            .open_native()
        {
            warn!("Serial port {port_name} reconnected");
            return Ok(Some(serial));
        }

        sleep(Duration::from_millis(100));
    }
}

struct InputHandler {
    pid: u16,
    non_interactive: bool,
    flush_deadline: Option<Instant>,
}

impl InputHandler {
    fn new(pid: u16, non_interactive: bool) -> Self {
        Self {
            pid,
            non_interactive,
            flush_deadline: None,
        }
    }

    fn flush_if_needed(&mut self, serial: &mut Port) -> Result<()> {
        let Some(deadline) = self.flush_deadline else {
            return Ok(());
        };

        if deadline <= Instant::now() {
            self.flush_deadline = None;
            #[cfg(target_os = "linux")]
            let _timer = linux::arm_timeout_workaround(Duration::from_millis(100));
            #[cfg(target_os = "macos")]
            let _timer = macos::arm_timeout_workaround(Duration::from_millis(100));
            serial.flush().ignore_timeout().into_diagnostic()?;
        }

        Ok(())
    }

    /// Handle user input from the terminal.
    ///
    /// Returns `true` if the program should continue running, `false` if it
    /// should exit.
    fn handle(&mut self, serial: &mut Port) -> Result<bool> {
        let mut bytes = Vec::new();
        let mut shortcut = None;
        const MAX_KEYS_PER_POLL: usize = 256;
        for _ in 0..MAX_KEYS_PER_POLL {
            let key = match key_event().into_diagnostic() {
                Ok(Some(event)) => event,
                Ok(None) => break,
                Err(_) if self.non_interactive => break,
                Err(err) => return Err(err),
            };

            if key.kind == KeyEventKind::Press {
                if key.modifiers.contains(KeyModifiers::CONTROL)
                    && let KeyCode::Char('c' | 'r') = key.code
                {
                    shortcut = Some(key.code);
                    break;
                }
                if let Some(encoded) = handle_key_event(key) {
                    bytes.extend_from_slice(&encoded);
                }
            }
        }

        self.flush_if_needed(serial)?;
        if !bytes.is_empty() {
            match serial.write_all(&bytes) {
                Ok(()) => {}
                Err(err) if err.kind() == ErrorKind::TimedOut => {
                    warn!("Serial write timed out; some input may not have been sent.");
                }
                Err(err) => return Err(err).into_diagnostic(),
            }
            if self.flush_deadline.is_none() {
                self.flush_deadline = Some(Instant::now() + Duration::from_millis(50));
            }
        }

        match shortcut {
            Some(KeyCode::Char('c')) => return Ok(false),
            Some(KeyCode::Char('r')) => {
                reset_after_flash(serial, self.pid).into_diagnostic()?;
            }
            _ => {}
        }

        Ok(true)
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::time::Duration;

    use nix::{
        sys::{
            signal::{self, SaFlags, SigAction, SigEvent, SigHandler, SigSet, SigevNotify, Signal},
            timer::{Expiration, Timer, TimerSetTimeFlags},
        },
        time::ClockId,
    };
    pub struct Workaround {
        _timer: Timer,
        previous_handler: SigHandler,
    }

    const SIGNAL: Signal = Signal::SIGALRM;

    impl Drop for Workaround {
        fn drop(&mut self) {
            unsafe { signal::signal(SIGNAL, self.previous_handler) }.unwrap();
        }
    }

    /// Sets a timer that will send a signal to interrupt the IO drain if it
    /// doesn't complete in the given amount of time.
    ///
    /// The timer is cancelled if the returned object is dropped (which happens
    /// after the IO operation returns). Implementation based on the second idea
    /// in https://stackoverflow.com/a/29307379 - as setting the O_NONBLOCK flag
    /// doesn't seem to work for us.
    pub fn arm_timeout_workaround(timeout: Duration) -> Workaround {
        extern "C" fn handle_signal(_signal: libc::c_int) {}

        // Register signal handler to prevent killing the program. The original
        // handler will be restored during cleanup.
        let handler = SigHandler::Handler(handle_signal);
        unsafe {
            signal::sigaction(
                SIGNAL,
                &SigAction::new(handler, SaFlags::empty(), SigSet::all()),
            )
            .unwrap()
        };
        let previous_handler = unsafe { signal::signal(SIGNAL, handler) }.unwrap();

        // Start a one-shot timer to raise our signal.
        let mut timer = Timer::new(
            ClockId::CLOCK_MONOTONIC,
            SigEvent::new(SigevNotify::SigevSignal {
                signal: SIGNAL,
                si_value: 0,
            }),
        )
        .unwrap();
        let expiration = Expiration::OneShot(timeout.into());
        let flags = TimerSetTimeFlags::empty();
        timer.set(expiration, flags).expect("could not set timer");

        Workaround {
            _timer: timer,
            previous_handler,
        }
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::time::Duration;

    use libc::{self, ITIMER_REAL, SIGALRM, c_int, itimerval, sigaction, sigemptyset, timeval};

    pub struct Workaround {
        previous_action: sigaction,
        previous_timer: itimerval,
    }

    impl Drop for Workaround {
        fn drop(&mut self) {
            unsafe {
                // Restore previous signal action
                libc::sigaction(SIGALRM, &self.previous_action, std::ptr::null_mut());

                // Restore previous timer (or cancel if none was set)
                libc::setitimer(ITIMER_REAL, &self.previous_timer, std::ptr::null_mut());
            }
        }
    }

    /// Sets a one-shot interval timer that will deliver SIGALRM after
    /// `timeout`. The timer and signal handler are restored when the
    /// returned object is dropped.
    pub fn arm_timeout_workaround(timeout: Duration) -> Workaround {
        unsafe extern "C" fn handle_signal(_signal: c_int) {}

        unsafe {
            // Install a simple handler for SIGALRM and capture the previous one
            let mut new_action: sigaction = std::mem::zeroed();
            sigemptyset(&mut new_action.sa_mask);
            new_action.sa_flags = 0;
            // On macOS, `sa_sigaction` is a function pointer stored as usize
            new_action.sa_sigaction = handle_signal as *const () as usize;

            let mut old_action: sigaction = std::mem::zeroed();
            libc::sigaction(SIGALRM, &new_action, &mut old_action);

            // Arm a one-shot real-time interval timer (ITIMER_REAL → SIGALRM)
            let timeout_tv = duration_to_timeval(timeout);
            let new_timer = itimerval {
                it_interval: timeval {
                    tv_sec: 0,
                    tv_usec: 0,
                },
                it_value: timeout_tv,
            };

            let mut old_timer: itimerval = std::mem::zeroed();
            libc::setitimer(ITIMER_REAL, &new_timer, &mut old_timer);

            Workaround {
                previous_action: old_action,
                previous_timer: old_timer,
            }
        }
    }

    fn duration_to_timeval(d: Duration) -> timeval {
        timeval {
            tv_sec: d.as_secs() as libc::time_t,
            tv_usec: d.subsec_micros() as libc::suseconds_t,
        }
    }
}

trait ErrorExt {
    fn ignore_timeout(self) -> Self;
}

impl ErrorExt for Result<(), io::Error> {
    fn ignore_timeout(self) -> Self {
        match self {
            Ok(_) => Ok(()),
            Err(e) if e.kind() == ErrorKind::TimedOut => Ok(()),
            Err(e) => Err(e),
        }
    }
}

fn key_event() -> std::io::Result<Option<KeyEvent>> {
    if !poll(Duration::ZERO)? {
        return Ok(None);
    }

    match read()? {
        Event::Key(key) => Ok(Some(key)),
        _ => Ok(None),
    }
}

fn deduce_log_format(elf: Option<&[u8]>) -> LogFormat {
    let metadata = Metadata::from_bytes(elf);
    let Some(log_format) = metadata.log_format() else {
        return LogFormat::Serial;
    };

    match log_format {
        "defmt-espflash" => LogFormat::Defmt,
        "serial" => LogFormat::Serial,
        other => {
            warn!("Unknown log format symbol: {other}. Defaulting to serial.");
            LogFormat::Serial
        }
    }
}

// Converts key events from crossterm into appropriate character/escape
// sequences which are then sent over the serial connection.
//
// Adapted from: https://github.com/dhylands/serial-monitor
fn handle_key_event(key_event: KeyEvent) -> Option<Vec<u8>> {
    // The following escape sequences come from the MicroPython codebase.
    //
    //  Up      ESC [A
    //  Down    ESC [B
    //  Right   ESC [C
    //  Left    ESC [D
    //  Home    ESC [H  or ESC [1~
    //  End     ESC [F  or ESC [4~
    //  Del     ESC [3~
    //  Insert  ESC [2~

    let mut buf = [0; 4];

    let key_str: Option<&[u8]> = match key_event.code {
        KeyCode::Backspace => Some(b"\x08"),
        KeyCode::Enter => Some(b"\r"),
        KeyCode::Left => Some(b"\x1b[D"),
        KeyCode::Right => Some(b"\x1b[C"),
        KeyCode::Home => Some(b"\x1b[H"),
        KeyCode::End => Some(b"\x1b[F"),
        KeyCode::Up => Some(b"\x1b[A"),
        KeyCode::Down => Some(b"\x1b[B"),
        KeyCode::Tab => Some(b"\x09"),
        KeyCode::Delete => Some(b"\x1b[3~"),
        KeyCode::Insert => Some(b"\x1b[2~"),
        KeyCode::Esc => Some(b"\x1b"),
        KeyCode::Char(ch) => {
            if key_event.modifiers & KeyModifiers::CONTROL == KeyModifiers::CONTROL {
                buf[0] = ch as u8;

                if ch.is_ascii_lowercase() || (ch == ' ') {
                    buf[0] &= 0x1f;
                    Some(&buf[0..1])
                } else if ('4'..='7').contains(&ch) {
                    // crossterm returns Control-4 thru 7 for \x1c thru \x1f
                    buf[0] = (buf[0] + 8) & 0x1f;
                    Some(&buf[0..1])
                } else {
                    Some(ch.encode_utf8(&mut buf).as_bytes())
                }
            } else {
                Some(ch.encode_utf8(&mut buf).as_bytes())
            }
        }
        _ => None,
    };

    key_str.map(|slice| slice.into())
}

/// Checks the monitor arguments and emits warnings if they are invalid.
pub fn check_monitor_args(
    monitor: &bool,
    monitor_args: &MonitorConfigArgs,
    non_interactive: bool,
) -> Result<()> {
    // Check if any monitor args are provided but monitor flag isn't set. The
    // ELF is not checked, as flashing always sets it to the image, nor
    // `--non-interactive`, which also applies to selecting the serial port.
    if !monitor
        && (monitor_args.log_format.is_some()
            || monitor_args.output_format.is_some()
            || monitor_args.processors.is_some()
            || monitor_args.no_reset
            || monitor_args.no_addresses
            || monitor_args.all_addresses
            || monitor_args.unwind_tables.is_some()
            || monitor_args.monitor_baud != 115_200)
    {
        warn!(
            "Monitor options were provided, but `--monitor/-M` flag isn't set. These options will be ignored."
        );
    }

    if !non_interactive && monitor_args.no_reset {
        warn!(
            "The `--no-reset` flag only applies when using the `--non-interactive` flag. Ignoring it."
        );
    }

    if monitor_args.no_addresses && monitor_args.all_addresses {
        log::warn!(
            "Using `--no-addresses` disables address resolution, making `--all-addresses` ineffective. Consider using only one of these flags."
        );
    }

    // Check if log-format is used with serial but output-format is specified
    if let Some(LogFormat::Serial) = monitor_args.log_format
        && monitor_args.output_format.is_some()
    {
        warn!(
            "Output format specified but log format is serial. The output format option will be ignored."
        );
    }

    // Check if log-format is defmt but no ELF file is provided
    if let Some(LogFormat::Defmt) = monitor_args.log_format
        && monitor_args.elf.is_none()
    {
        warn!(
            "Log format `defmt` requires an ELF file. Please provide one with the `--elf` option."
        );
    }

    Ok(())
}
