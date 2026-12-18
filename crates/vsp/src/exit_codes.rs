//! Process exit codes and structured error types for `vsp`.
//!
//! Exit code semantics are locked by ADR 0001:
//! - `0`: Ok / clean check / ordinary preview / `--help` / `--version`
//! - `1`: Operational, audit, or validation failure
//! - `2`: Target missing (path, profile, preset, pack, or bundle)
//! - `3`: Complete negative check (`detect` no match, or `diff --check` verified drift)
//! - `4`: Usage, config, selector, or module composition/conflict error
//! - `5`: Safety guard refusal before write
//! - `6`: Retryable lock, preimage, or partial apply error
//! - `7`: Incomplete observation or verification unavailable

use std::fmt;
use std::io;
use thiserror::Error;

/// Canonical process exit codes returned by the `vsp` CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ExitCode {
    /// Success, clean check, ordinary preview, `--help`, or `--version`.
    Ok = 0,
    /// Operational, audit, or validation failure.
    Operational = 1,
    /// Requested target is missing (path, profile, preset, pack, or bundle).
    TargetMissing = 2,
    /// Complete negative check (`detect` found no match, or `diff --check` found drift).
    NegativeCheck = 3,
    /// Usage error, invalid configuration, missing selector, or module composition conflict.
    UsageOrConfig = 4,
    /// Safety guard refusal before mutating target state.
    SafetyRefusal = 5,
    /// Retryable lock contention, preimage mismatch, or partial apply failure.
    RetryableLock = 6,
    /// Incomplete observation or verification unavailable (e.g., failed `code --list-extensions`).
    IncompleteObservation = 7,
}

impl ExitCode {
    /// Returns the raw POSIX exit status code as `i32`.
    #[must_use]
    pub const fn as_i32(self) -> i32 {
        self as i32
    }
}

impl fmt::Display for ExitCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.as_i32())
    }
}

/// Unified error type carrying a deterministic [`ExitCode`].
#[derive(Debug, Error)]
pub enum VspError {
    /// Operational, IO, parse, or validation failure (exit `1`).
    #[error("{0}")]
    Operational(String),

    /// Missing target path, profile, preset, pack, or bundle (exit `2`).
    #[error("{0}")]
    TargetMissing(String),

    /// Complete negative check result (exit `3`).
    #[error("{0}")]
    NegativeCheck(String),

    /// Invalid CLI usage, configuration, selector, or DAG composition error (exit `4`).
    #[error("{0}")]
    UsageOrConfig(String),

    /// Safety guard refusal before mutation (exit `5`).
    #[error("{0}")]
    SafetyRefusal(String),

    /// Retryable lock or preimage mismatch (exit `6`).
    #[error("{0}")]
    RetryableLock(String),

    /// Incomplete observation or unavailable external verification (exit `7`).
    #[error("{0}")]
    IncompleteObservation(String),
}

impl VspError {
    /// Maps this error variant to its authoritative [`ExitCode`].
    #[must_use]
    pub const fn exit_code(&self) -> ExitCode {
        match self {
            Self::Operational(_) => ExitCode::Operational,
            Self::TargetMissing(_) => ExitCode::TargetMissing,
            Self::NegativeCheck(_) => ExitCode::NegativeCheck,
            Self::UsageOrConfig(_) => ExitCode::UsageOrConfig,
            Self::SafetyRefusal(_) => ExitCode::SafetyRefusal,
            Self::RetryableLock(_) => ExitCode::RetryableLock,
            Self::IncompleteObservation(_) => ExitCode::IncompleteObservation,
        }
    }

    /// Returns a stable `snake_case` machine-readable kind identifier for this error variant.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Operational(_) => "operational",
            Self::TargetMissing(_) => "target_missing",
            Self::NegativeCheck(_) => "negative_check",
            Self::UsageOrConfig(_) => "usage_or_config",
            Self::SafetyRefusal(_) => "safety_refusal",
            Self::RetryableLock(_) => "retryable_lock",
            Self::IncompleteObservation(_) => "incomplete_observation",
        }
    }
}

/// Convenience result alias used throughout `vsp`.
pub type VspResult<T> = Result<T, VspError>;

/// Writes raw `bytes` to `writer` and flushes it, treating [`io::ErrorKind::BrokenPipe`] as a
/// clean `Ok(())` while propagating all other I/O errors as [`VspError::Operational`].
///
/// # Errors
///
/// Returns [`VspError::Operational`] (exit `1`) on any non-`BrokenPipe` write or flush failure.
pub fn write_bytes_broken_pipe_safe<W: io::Write>(writer: &mut W, bytes: &[u8]) -> VspResult<()> {
    match writer.write_all(bytes).and_then(|()| writer.flush()) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(err) => Err(VspError::Operational(format!(
            "failed to write to stdout: {err}"
        ))),
    }
}

/// Writes a single UTF-8 `line` followed by `\n` to `writer` and flushes it, treating
/// [`io::ErrorKind::BrokenPipe`] as a clean `Ok(())` while propagating all other I/O errors as
/// [`VspError::Operational`].
///
/// # Errors
///
/// Returns [`VspError::Operational`] (exit `1`) on any non-`BrokenPipe` write or flush failure.
pub fn write_line_broken_pipe_safe<W: io::Write>(writer: &mut W, line: &str) -> VspResult<()> {
    match writer
        .write_all(line.as_bytes())
        .and_then(|()| writer.write_all(b"\n"))
        .and_then(|()| writer.flush())
    {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(err) => Err(VspError::Operational(format!(
            "failed to write to stdout: {err}"
        ))),
    }
}

/// Writes raw bytes to process stdout and flushes, treating [`io::ErrorKind::BrokenPipe`] as
/// clean `Ok(())` while propagating all other I/O errors as [`VspError::Operational`].
///
/// # Errors
///
/// Returns [`VspError::Operational`] (exit `1`) on any non-`BrokenPipe` write or flush failure.
pub fn write_stdout_bytes(bytes: &[u8]) -> VspResult<()> {
    let stdout = io::stdout();
    let mut handle = stdout.lock();
    write_bytes_broken_pipe_safe(&mut handle, bytes)
}

/// Writes UTF-8 text to process stdout and flushes, treating [`io::ErrorKind::BrokenPipe`] as
/// clean `Ok(())` while propagating all other I/O errors as [`VspError::Operational`].
///
/// # Errors
///
/// Returns [`VspError::Operational`] (exit `1`) on any non-`BrokenPipe` write or flush failure.
pub fn write_stdout(text: &str) -> VspResult<()> {
    write_stdout_bytes(text.as_bytes())
}

/// Writes a single UTF-8 line terminated with `\n` to process stdout and flushes, treating
/// [`io::ErrorKind::BrokenPipe`] as clean `Ok(())` while propagating all other I/O errors as
/// [`VspError::Operational`].
///
/// # Errors
///
/// Returns [`VspError::Operational`] (exit `1`) on any non-`BrokenPipe` write or flush failure.
pub fn write_stdout_line(line: &str) -> VspResult<()> {
    let stdout = io::stdout();
    let mut handle = stdout.lock();
    write_line_broken_pipe_safe(&mut handle, line)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FailingWriter {
        write_err: Option<io::ErrorKind>,
        flush_err: Option<io::ErrorKind>,
    }

    impl io::Write for FailingWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if let Some(kind) = self.write_err {
                return Err(io::Error::new(kind, "injected write error"));
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            if let Some(kind) = self.flush_err {
                return Err(io::Error::new(kind, "injected flush error"));
            }
            Ok(())
        }
    }

    #[test]
    fn broken_pipe_safe_writers_emit_exact_bytes_on_success() {
        let mut buf = Vec::new();
        write_bytes_broken_pipe_safe(&mut buf, b"hello").expect("write bytes");
        write_line_broken_pipe_safe(&mut buf, " world").expect("write line");
        assert_eq!(buf, b"hello world\n");
    }

    #[test]
    fn broken_pipe_on_write_or_flush_returns_ok_without_panicking() {
        let mut on_write = FailingWriter {
            write_err: Some(io::ErrorKind::BrokenPipe),
            flush_err: None,
        };
        write_bytes_broken_pipe_safe(&mut on_write, b"payload").expect("broken pipe on write");
        write_line_broken_pipe_safe(&mut on_write, "payload").expect("broken pipe line on write");

        let mut on_flush = FailingWriter {
            write_err: None,
            flush_err: Some(io::ErrorKind::BrokenPipe),
        };
        write_bytes_broken_pipe_safe(&mut on_flush, b"payload").expect("broken pipe on flush");
        write_line_broken_pipe_safe(&mut on_flush, "payload").expect("broken pipe line on flush");
    }

    #[test]
    fn non_broken_pipe_errors_propagate_as_operational() {
        let mut perm_denied = FailingWriter {
            write_err: Some(io::ErrorKind::PermissionDenied),
            flush_err: None,
        };
        let err = write_bytes_broken_pipe_safe(&mut perm_denied, b"payload")
            .expect_err("permission denied must propagate");
        assert_eq!(err.exit_code(), ExitCode::Operational);
        assert!(err.to_string().contains("failed to write to stdout"));

        let line_err = write_line_broken_pipe_safe(&mut perm_denied, "payload")
            .expect_err("line permission denied must propagate");
        assert_eq!(line_err.exit_code(), ExitCode::Operational);

        let mut flush_zero = FailingWriter {
            write_err: None,
            flush_err: Some(io::ErrorKind::WriteZero),
        };
        let err = write_bytes_broken_pipe_safe(&mut flush_zero, b"payload")
            .expect_err("flush write zero must propagate");
        assert_eq!(err.exit_code(), ExitCode::Operational);

        let line_flush_err = write_line_broken_pipe_safe(&mut flush_zero, "payload")
            .expect_err("line flush write zero must propagate");
        assert_eq!(line_flush_err.exit_code(), ExitCode::Operational);
    }

    #[cfg(unix)]
    #[test]
    fn real_closed_os_pipe_returns_ok_without_panicking() {
        use std::io::Write as _;
        use std::os::unix::net::UnixStream;

        let (mut writer, reader) = UnixStream::pair().expect("unix stream pair");
        drop(reader);

        // Confirm the OS returns EPIPE / BrokenPipe on a raw write before exercising the helpers.
        let raw_err = writer
            .write_all(b"probe")
            .expect_err("closed peer must return broken pipe");
        assert_eq!(raw_err.kind(), io::ErrorKind::BrokenPipe);

        write_bytes_broken_pipe_safe(&mut writer, b"closed pipe bytes")
            .expect("broken pipe bytes must return Ok");
        write_line_broken_pipe_safe(&mut writer, "closed pipe line")
            .expect("broken pipe line must return Ok");
    }
}
