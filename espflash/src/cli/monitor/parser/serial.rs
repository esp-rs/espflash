use std::io::Write;

use crate::cli::monitor::parser::InputParser;

/// Serial parser.
#[derive(Debug)]
pub struct Serial;

impl InputParser for Serial {
    fn feed(&mut self, bytes: &[u8], out: &mut dyn Write) -> std::io::Result<()> {
        out.write_all(bytes)
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, ErrorKind};

    use super::*;

    /// A writer whose reader has gone away, like stdout piped into `head`.
    struct ClosedPipe;

    impl Write for ClosedPipe {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(ErrorKind::BrokenPipe.into())
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(ErrorKind::BrokenPipe.into())
        }
    }

    #[test]
    fn closed_output_is_an_error_not_a_panic() {
        let err = Serial.feed(b"hello", &mut ClosedPipe).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::BrokenPipe);
    }
}
