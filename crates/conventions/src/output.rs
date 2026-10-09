//! What a program writes, and where. Every writer writes whole lines, never
//! panics and returns the write's error, because what a failed write means
//! depends on what was being written.

use std::io::{self, Write as _};

use serde::Serialize;

use crate::Exit;

fn line(document: &impl Serialize) -> io::Result<String> {
    let mut line = serde_json::to_string(document)?;
    line.push('\n');
    Ok(line)
}

/// Write `text` to stdout as it is: a result already rendered, or requested
/// help or version output.
///
/// # Errors
///
/// Returns the write's error.
pub fn stdout(text: &str) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(text.as_bytes())?;
    stdout.flush()
}

/// Write `text` to stderr as it is: a line already rendered, or a prompt.
///
/// # Errors
///
/// Returns the write's error.
pub fn stderr(text: &str) -> io::Result<()> {
    io::stderr().lock().write_all(text.as_bytes())
}

/// Write `document` to stdout as one line of compact JSON.
///
/// # Errors
///
/// Returns the error of the encoding or of the write.
pub fn result(document: &impl Serialize) -> io::Result<()> {
    stdout(&line(document)?)
}

/// Write `document` to stderr as one line of compact JSON: an event or an
/// audit line.
///
/// # Errors
///
/// Returns the error of the encoding or of the write.
pub fn event(document: &impl Serialize) -> io::Result<()> {
    stderr(&line(document)?)
}

fn diagnostic_text(program: &str, reason: &str) -> String {
    let printable: String = reason
        .chars()
        .map(|character| {
            if character.is_control() && character != '\t' && character != '\n' {
                '?'
            } else {
                character
            }
        })
        .collect();
    let reason = printable.strip_suffix('\n').unwrap_or(&printable);
    let mut text = String::new();
    for line in reason.split('\n') {
        text.push_str(program);
        text.push_str(": ");
        text.push_str(line);
        text.push('\n');
    }
    text
}

/// Write a diagnostic to stderr, prefixing every reason line with `<program>: `.
/// Control characters other than tab and line feed become `?`. A trailing
/// line feed adds no line; an empty reason gives one prefixed empty line.
///
/// # Errors
///
/// Returns the write's error.
pub fn diagnostic(program: &str, reason: &str) -> io::Result<()> {
    stderr(&diagnostic_text(program, reason))
}

/// The exit of a command whose result document was `written`, when it would
/// otherwise end with `exit`. A result that cannot be delivered is a failure:
/// a command that would have exited 0 writes `<program>: cannot write the
/// result: <reason>` to stderr and fails. One that was already failing keeps
/// its status.
#[must_use]
pub fn finish(program: &str, written: io::Result<()>, exit: Exit) -> Exit {
    match written {
        Err(error) if exit == Exit::Done => {
            let _ = diagnostic(program, &format!("cannot write the result: {error}"));
            Exit::Failed
        }
        _ => exit,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::io;

    use serde::Serialize;

    use super::{diagnostic_text, finish, line};
    use crate::Exit;

    #[test]
    fn diagnostic_reasons_are_printable_and_each_line_is_prefixed() {
        for (reason, expected) in [
            ("plain", "p: plain\n"),
            ("\u{1b}\r\u{7f}\u{85}", "p: ????\n"),
            ("a\tb", "p: a\tb\n"),
            ("a\nb\n", "p: a\np: b\n"),
            ("a\r\nb", "p: a?\np: b\n"),
            ("", "p: \n"),
            ("\n", "p: \n"),
            ("a\n\n", "p: a\np: \n"),
        ] {
            assert_eq!(diagnostic_text("p", reason), expected, "{reason:?}");
        }
    }

    #[derive(Serialize)]
    struct Document {
        ok: bool,
        error: Option<&'static str>,
    }

    #[test]
    fn a_document_is_one_line_of_compact_json() {
        let document = Document {
            ok: true,
            error: None,
        };
        assert_eq!(line(&document).unwrap(), "{\"ok\":true,\"error\":null}\n");
    }

    #[test]
    fn a_document_that_cannot_be_encoded_is_an_error_not_a_panic() {
        let unencodable = std::collections::BTreeMap::from([((1, 2), 3)]);
        assert!(line(&unencodable).is_err());
    }

    #[test]
    fn a_failed_result_write_fails_only_a_command_that_was_succeeding() {
        let failed = || Err(io::Error::from(io::ErrorKind::BrokenPipe));
        assert_eq!(finish("program", Ok(()), Exit::Done), Exit::Done);
        assert_eq!(finish("program", failed(), Exit::Done), Exit::Failed);
        assert_eq!(finish("program", failed(), Exit::Failed), Exit::Failed);
        assert_eq!(finish("program", failed(), Exit::Usage), Exit::Usage);
        assert_eq!(finish("program", Ok(()), Exit::Usage), Exit::Usage);
    }
}
