//! Text out of a PDF.
//!
//! A PDF is untrusted input and its parsers can panic, loop or overflow the stack on a bad
//! one, so each file is read in a child process: this same program, started with
//! `CHILD_ARG`. Whatever a file does to the parser, the server only sees that it failed.

use std::{
    io::{Read, Write},
    panic::catch_unwind,
    process::{ExitCode, Stdio},
    time::Duration,
};

use tokio::{io::AsyncWriteExt, process::Command, sync::Semaphore, time::timeout};

pub const CHILD_ARG: &str = "extract-pdf-text";
/// A PDF of a few megabytes can take hundreds to read, so only this many are read at once.
static SLOTS: Semaphore = Semaphore::const_new(2);
#[cfg(target_os = "linux")]
const MEMORY_LIMIT: u64 = 768 * 1024 * 1024;
const TIME_LIMIT: Duration = Duration::from_secs(15);

/// The text of a PDF. The error is for the log, not for the caller.
pub async fn extract_text(bytes: Vec<u8>) -> Result<String, String> {
    let _slot = SLOTS.acquire().await.map_err(|err| err.to_string())?;
    let program = std::env::current_exe().map_err(|err| err.to_string())?;
    let mut child = Command::new(program)
        .arg(CHILD_ARG)
        // The parser has no use for the server's secrets.
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        // Dropping the future on a timeout or a closed connection ends the child too.
        .kill_on_drop(true)
        .spawn()
        .map_err(|err| format!("could not start the PDF reader: {err}"))?;
    let mut stdin = child.stdin.take().ok_or("the PDF reader has no input")?;
    let work = async {
        // The child reads everything before it writes, so this cannot block on its output.
        // A failed write means it died, which its exit status reports better.
        let _ = stdin.write_all(&bytes).await;
        drop(stdin);
        child.wait_with_output().await
    };
    let output = timeout(TIME_LIMIT, work)
        .await
        .map_err(|_| "the PDF took too long to read".to_owned())?
        .map_err(|err| err.to_string())?;
    if !output.status.success() {
        return Err(format!("the PDF could not be read ({})", output.status));
    }
    String::from_utf8(output.stdout).map_err(|err| err.to_string())
}

/// What the child process runs: a PDF on stdin, its text on stdout.
pub fn run_child() -> ExitCode {
    // A small file can unpack to gigabytes. Past the limit the child stops, not the server.
    #[cfg(target_os = "linux")]
    if rlimit::setrlimit(rlimit::Resource::AS, MEMORY_LIMIT, MEMORY_LIMIT).is_err() {
        return ExitCode::FAILURE;
    }
    let mut bytes = Vec::new();
    if std::io::stdin().read_to_end(&mut bytes).is_err() {
        return ExitCode::FAILURE;
    }
    match read_text(&bytes).map(|text| std::io::stdout().write_all(text.as_bytes())) {
        Some(Ok(())) => ExitCode::SUCCESS,
        _ => ExitCode::FAILURE,
    }
}

/// `pdf-extract` has the better layout, but it splits Thai words with spaces, and finds no
/// text or panics on some files. `lopdf` reads those, unless it finds nothing either.
fn read_text(bytes: &[u8]) -> Option<String> {
    let first = catch_unwind(|| pdf_extract::extract_text_from_mem(bytes).ok()).ok().flatten();
    if first.as_ref().is_some_and(|text| !text.contains(is_thai) && !text.trim().is_empty()) {
        return first;
    }
    let second = catch_unwind(|| {
        let document = lopdf::Document::load_mem(bytes).ok()?;
        let pages: Vec<u32> = document.get_pages().into_keys().collect();
        document.extract_text(&pages).ok()
    });
    second.ok().flatten().filter(|text| !text.trim().is_empty()).or(first)
}

fn is_thai(c: char) -> bool {
    matches!(c, '\u{0E00}'..='\u{0E7F}')
}

#[cfg(test)]
mod tests {
    use super::read_text;

    #[test]
    fn reads_english_and_keeps_thai_words_whole() {
        let english = read_text(include_bytes!("../../tests/fixtures/english.pdf")).unwrap();
        assert_eq!(english.trim(), "The knowledge base remembers this sentence.");
        let thai = read_text(include_bytes!("../../tests/fixtures/thai.pdf")).unwrap();
        assert_eq!(thai.trim(), "ภาษาไทยทดสอบ");
    }

    #[test]
    fn a_broken_file_is_refused() {
        for bytes in [&b""[..], b"not a pdf", b"%PDF-1.4\ntrailer << /Root 9 0 R >>"] {
            assert_eq!(read_text(bytes), None);
        }
    }
}
