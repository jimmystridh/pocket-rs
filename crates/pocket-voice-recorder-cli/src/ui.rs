//! What the user sees.
//!
//! Results go to stdout: text, or with `--json` one JSON document. Notes, warnings,
//! errors and progress go to stderr, so `--json` output stays clean for scripts.

use std::fmt::Display;
use std::io::Write;
use std::sync::{Arc, Mutex, MutexGuard};

use indicatif::{ProgressBar, ProgressDrawTarget, ProgressStyle};

/// How text is drawn on a terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    Plain,
    Bold,
    Dim,
    Green,
    Yellow,
    Red,
    Cyan,
}

impl Style {
    fn code(self) -> &'static str {
        match self {
            Self::Plain => "",
            Self::Bold => "1",
            Self::Dim => "2",
            Self::Green => "32",
            Self::Yellow => "33",
            Self::Red => "31",
            Self::Cyan => "36",
        }
    }
}

struct Inner {
    out: Box<dyn Write + Send>,
    err: Box<dyn Write + Send>,
    json: bool,
    color: bool,
    progress: bool,
}

/// The output streams and how to use them. Cheap to clone; clones share the streams.
#[derive(Clone)]
pub struct Ui(Arc<Mutex<Inner>>);

impl std::fmt::Debug for Ui {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ui").finish_non_exhaustive()
    }
}

impl Ui {
    /// Output to `out` and `err`. `color` and `progress` only make sense on a terminal.
    pub fn new(
        out: Box<dyn Write + Send>,
        err: Box<dyn Write + Send>,
        json: bool,
        color: bool,
        progress: bool,
    ) -> Self {
        Self(Arc::new(Mutex::new(Inner {
            out,
            err,
            json,
            color,
            progress: progress && !json,
        })))
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether results are JSON.
    pub fn is_json(&self) -> bool {
        self.inner().json
    }

    pub fn set_json(&self, json: bool) {
        let mut inner = self.inner();
        inner.json = json;
        inner.progress &= !json;
    }

    /// `text` in `style`, if colors are on.
    pub fn paint(&self, text: impl Display, style: Style) -> String {
        if self.inner().color && style != Style::Plain {
            format!("\x1b[{}m{text}\x1b[0m", style.code())
        } else {
            text.to_string()
        }
    }

    fn write_err(&self, line: &str) {
        let mut inner = self.inner();
        let _ = writeln!(inner.err, "{line}");
        let _ = inner.err.flush();
    }

    /// A line on stderr: what is happening.
    pub fn note(&self, text: impl Display) {
        let line = self.paint(text, Style::Dim);
        self.write_err(&line);
    }

    /// A line on stderr that is good news.
    pub fn success(&self, text: impl Display) {
        let line = self.paint(text, Style::Green);
        self.write_err(&line);
    }

    /// A warning on stderr.
    pub fn warn(&self, text: impl Display) {
        let line = format!("{} {text}", self.paint("warning:", Style::Yellow));
        self.write_err(&line);
    }

    /// An error on stderr.
    pub fn error(&self, text: impl Display) {
        let line = format!("{} {text}", self.paint("error:", Style::Red));
        self.write_err(&line);
    }

    /// Text on stderr, as is.
    pub fn raw_err(&self, text: impl Display) {
        let mut inner = self.inner();
        let _ = write!(inner.err, "{text}");
        let _ = inner.err.flush();
    }

    /// Bytes on stdout, as they are: audio.
    pub fn bytes(&self, data: &[u8]) {
        let mut inner = self.inner();
        let _ = inner.out.write_all(data);
        let _ = inner.out.flush();
    }

    /// A line of the result, unless the result is JSON.
    pub fn line(&self, text: impl Display) {
        let mut inner = self.inner();
        if !inner.json {
            let _ = writeln!(inner.out, "{text}");
            let _ = inner.out.flush();
        }
    }

    /// The result as JSON, if the result is JSON.
    pub fn emit(&self, value: &serde_json::Value) {
        let mut inner = self.inner();
        if inner.json {
            let _ = serde_json::to_writer_pretty(&mut inner.out, value);
            let _ = writeln!(inner.out);
            let _ = inner.out.flush();
        }
    }

    /// One JSON object on a line of its own, for streams of results (`watch`).
    pub fn emit_line(&self, value: &serde_json::Value) {
        let mut inner = self.inner();
        if inner.json {
            let _ = serde_json::to_writer(&mut inner.out, value);
            let _ = writeln!(inner.out);
            let _ = inner.out.flush();
        }
    }

    /// A progress bar for `total` bytes, drawn only on a terminal.
    pub fn progress(&self, label: &str) -> Progress {
        if !self.inner().progress {
            return Progress(None);
        }
        let bar = ProgressBar::with_draw_target(None, ProgressDrawTarget::stderr());
        bar.set_style(
            ProgressStyle::with_template(
                "  {msg} {bar:30.cyan/blue} {bytes}/{total_bytes} {binary_bytes_per_sec} {eta}",
            )
            .unwrap_or_else(|_| ProgressStyle::default_bar()),
        );
        bar.set_message(label.to_owned());
        Progress(Some(bar))
    }
}

/// A progress bar, or nothing when not on a terminal.
#[derive(Debug)]
pub struct Progress(Option<ProgressBar>);

impl Progress {
    pub fn update(&self, received: u64, total: Option<u64>) {
        if let Some(bar) = &self.0 {
            if let Some(total) = total
                && bar.length() != Some(total)
            {
                bar.set_length(total);
            }
            bar.set_position(received);
        }
    }

    pub fn clear(&self) {
        if let Some(bar) = &self.0 {
            bar.finish_and_clear();
        }
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Lines of a table, columns padded to their widest cell.
pub fn table(header: &[&str], rows: &[Vec<String>]) -> Vec<String> {
    let mut widths: Vec<usize> = header.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if let Some(width) = widths.get_mut(i) {
                *width = (*width).max(cell.chars().count());
            }
        }
    }
    let format = |cells: Vec<&str>| {
        cells
            .iter()
            .zip(&widths)
            .map(|(cell, width)| format!("{cell:<width$}"))
            .collect::<Vec<_>>()
            .join("  ")
            .trim_end()
            .to_owned()
    };
    let mut lines = vec![format(header.to_vec())];
    lines.extend(
        rows.iter()
            .map(|row| format(row.iter().map(String::as_str).collect())),
    );
    lines
}

/// A byte count with thousands separators.
pub fn bytes(n: u64) -> String {
    pocket_voice_recorder::group_thousands(n)
}

#[cfg(test)]
pub mod capture {
    //! A [`Ui`] that writes into buffers.

    use std::io::Write;
    use std::sync::{Arc, Mutex};

    use super::Ui;

    /// A shared buffer.
    #[derive(Debug, Clone, Default)]
    pub struct Buffer(Arc<Mutex<Vec<u8>>>);

    impl Buffer {
        pub fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
        }
    }

    impl Write for Buffer {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    pub fn ui(json: bool) -> (Ui, Buffer, Buffer) {
        let (out, err) = (Buffer::default(), Buffer::default());
        let ui = Ui::new(
            Box::new(out.clone()),
            Box::new(err.clone()),
            json,
            false,
            false,
        );
        (ui, out, err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_pad_columns() {
        let lines = table(
            &["Date", "Name"],
            &[
                vec!["2026-12-01".into(), "a".into()],
                vec!["x".into(), "longer".into()],
            ],
        );
        assert_eq!(
            lines,
            ["Date        Name", "2026-12-01  a", "x           longer"]
        );
    }

    #[test]
    fn json_mode_keeps_text_off_stdout() {
        let (ui, out, err) = capture::ui(true);
        ui.line("human");
        ui.note("note");
        ui.emit(&serde_json::json!({"ok": true}));
        assert_eq!(out.text(), "{\n  \"ok\": true\n}\n");
        assert_eq!(err.text(), "note\n");
    }
}
