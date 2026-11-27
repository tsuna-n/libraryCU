use std::{
    cell::RefCell,
    io::{self, IsTerminal},
    path::PathBuf,
};

use anyhow::{Result, bail};
use console::{Key, Term};

use crate::{answer, cli::args::TuiArgs, config, knowledge, scanner, security};

#[cfg(unix)]
mod unix;

pub fn run(args: TuiArgs, no_color: bool) -> Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        bail!(
            "TUI requires interactive stdin and stdout; use lbc search QUERY --json, lbc list --json or lbc inspect ID --json"
        );
    }
    let root = scanner::find_project_root(&args.project)?;
    let loaded = config::load()?;
    let mut app = App::new(root, loaded.config.output.language)?;
    let term = Term::stdout();
    #[cfg(unix)]
    let _terminal = unix::TerminalGuard::install()?;
    let plain = no_color
        || std::env::var_os("NO_COLOR").is_some()
        || std::env::var("TERM").is_ok_and(|value| value == "dumb");
    // shortcut: resize redraws on the next key; add event polling if live resize is needed.
    loop {
        let (height, width) = term.size();
        if !plain {
            term.clear_screen()?;
        }
        term.write_line(&app.render(width as usize, height as usize))?;
        // Each read restores terminal mode; Ctrl-C is handled as a key, not a signal.
        let key = term.read_key_raw()?;
        match app.handle(
            key,
            (height as usize).saturating_sub(9).max(1),
            (width as usize).saturating_sub(1),
        ) {
            Ok(false) => return Ok(()),
            Ok(true) => {}
            Err(error) => app.message = error.to_string(),
        }
    }
}

struct App {
    session: knowledge::retrieval::KnowledgeSession,
    language: String,
    entries: Vec<knowledge::KnowledgeDocument>,
    selected: usize,
    inspected: Option<knowledge::KnowledgeDocument>,
    offset: usize,
    query: String,
    editing: Option<String>,
    message: String,
    body_cache: RefCell<Option<WrappedBodyCache>>,
}

struct WrappedBodyCache {
    raw_body: String,
    width: usize,
    lines: Vec<String>,
}

impl App {
    fn new(project: PathBuf, language: String) -> Result<Self> {
        let session = knowledge::retrieval::KnowledgeSession::new(
            &project,
            knowledge::retrieval::RetrievalScope::All,
        )?;
        let mut app = Self {
            session,
            language,
            entries: Vec::new(),
            selected: 0,
            inspected: None,
            offset: 0,
            query: String::new(),
            editing: None,
            message: String::new(),
            body_cache: RefCell::new(None),
        };
        app.search("")?;
        Ok(app)
    }

    fn search(&mut self, query: &str) -> Result<()> {
        let (entries, invalid) = if query.trim().is_empty() {
            let (documents, invalid) = self.session.documents()?;
            (documents.to_vec(), invalid.len())
        } else {
            let language = answer::choose_language(&self.language, query);
            let report = self.session.retrieve(query, &language)?;
            (
                report
                    .results
                    .into_iter()
                    .filter(answer::is_adequate)
                    .map(|result| result.document)
                    .collect(),
                report.invalid.len(),
            )
        };
        self.entries = entries;
        self.query = query.to_owned();
        self.selected = 0;
        self.offset = 0;
        self.inspected = None;
        *self.body_cache.borrow_mut() = None;
        self.message = if invalid > 0 && !crate::output::is_quiet() {
            format!("{invalid} invalid document(s); run lbc index for details")
        } else {
            String::new()
        };
        Ok(())
    }

    fn cached_body_lines(&self, body: &str, width: usize) -> Vec<String> {
        let mut cache = self.body_cache.borrow_mut();
        if let Some(cached) = cache.as_ref()
            && cached.width == width
            && cached.raw_body == body
        {
            return cached.lines.clone();
        }
        let lines = body_lines(body, width);
        *cache = Some(WrappedBodyCache {
            raw_body: body.to_owned(),
            width,
            lines: lines.clone(),
        });
        lines
    }

    fn cached_body_line_count(&self, body: &str, width: usize) -> usize {
        let mut cache = self.body_cache.borrow_mut();
        if let Some(cached) = cache.as_ref()
            && cached.width == width
            && cached.raw_body == body
        {
            return cached.lines.len();
        }
        let lines = body_lines(body, width);
        let len = lines.len();
        *cache = Some(WrappedBodyCache {
            raw_body: body.to_owned(),
            width,
            lines,
        });
        len
    }

    fn handle(&mut self, key: Key, page: usize, width: usize) -> Result<bool> {
        if matches!(key, Key::CtrlC | Key::Char('\u{4}')) {
            return Ok(false);
        }
        if let Some(query) = &mut self.editing {
            match key {
                Key::Escape => self.editing = None,
                Key::Enter => {
                    let query = self.editing.take().unwrap();
                    self.search(&query)?;
                }
                Key::Backspace => {
                    query.pop();
                }
                Key::Char(c) if !c.is_control() => {
                    if query.len() + c.len_utf8() <= knowledge::retrieval::MAX_QUERY_BYTES {
                        query.push(c);
                    } else {
                        self.message = "Query is limited to 8 KB".to_owned();
                    }
                }
                _ => {}
            }
            return Ok(true);
        }
        match key {
            Key::Char('q') => return Ok(false),
            Key::Char('/') => {
                self.inspected = None;
                self.editing = Some(self.query.clone());
            }
            Key::Char('l') => self.search("")?,
            Key::Escape => {
                self.inspected = None;
            }
            Key::Enter if self.inspected.is_none() => {
                if let Some(source_id) =
                    self.entries.get(self.selected).map(|e| e.source_id.clone())
                {
                    self.inspected = Some(self.session.inspect(&source_id)?.clone());
                    self.offset = 0;
                }
            }
            key => {
                let (position, last) = if let Some(entry) = &self.inspected {
                    let count = self.cached_body_line_count(&entry.body, width);
                    (&mut self.offset, count.saturating_sub(page))
                } else {
                    (&mut self.selected, self.entries.len().saturating_sub(1))
                };
                *position = (*position).min(last);
                *position = match key {
                    Key::ArrowUp | Key::Char('k') => position.saturating_sub(1),
                    Key::ArrowDown | Key::Char('j') => position.saturating_add(1).min(last),
                    Key::PageUp => position.saturating_sub(page),
                    Key::PageDown => position.saturating_add(page).min(last),
                    Key::Home => 0,
                    Key::End => last,
                    _ => (*position).min(last),
                };
            }
        }
        Ok(true)
    }

    fn render(&self, width: usize, height: usize) -> String {
        let mut lines = vec![format!(
            "libraryCube | {}",
            if self.inspected.is_some() {
                "Inspect"
            } else if self.query.trim().is_empty() {
                "List"
            } else {
                "Search"
            }
        )];
        if width < 40 || height < 14 {
            lines.push("Resize to at least 40 columns x 14 rows; q quits".to_owned());
        } else if let Some(entry) = &self.inspected {
            lines.push("Up/Down j/k: scroll | PgUp/PgDn".to_owned());
            lines.push("Home/End | Esc: back | q: quit".to_owned());
            lines.push(format!("Title: {}", entry.title));
            lines.push(format!("Source: {} | {}", entry.source, entry.source_id));
            lines.push(format!("Locator: {}", entry.path));
            lines.push(format!(
                "Kind: {} | Verification: {}",
                entry.kind, entry.verification_status
            ));
            let body = self.cached_body_lines(&entry.body, width.saturating_sub(1));
            let offset = self
                .offset
                .min(body.len().saturating_sub(height.saturating_sub(9)));
            lines.push(format!("Body (line {}):", offset + 1));
            lines.extend(body.into_iter().skip(offset));
        } else {
            lines.push("Up/Down j/k: select | Enter: inspect".to_owned());
            lines.push("/: search | l: list | q: quit".to_owned());
            lines.push(match &self.editing {
                Some(query) => format!("Search: {query}_ (Enter: submit, Esc: cancel)"),
                None => format!("Query: {}", self.query),
            });
            lines.push(self.message.clone());
            let count = ((height.saturating_sub(11)) / 2).max(1);
            let start = self.selected / count * count;
            lines.push(format!(
                "Entries: {} | selected: {}",
                self.entries.len(),
                if self.entries.is_empty() {
                    0
                } else {
                    self.selected + 1
                }
            ));
            for (index, entry) in self.entries.iter().enumerate().skip(start).take(count) {
                lines.push(format!(
                    "{} {}",
                    if index == self.selected { ">" } else { " " },
                    entry.title
                ));
            }
            if let Some(entry) = self.entries.get(self.selected) {
                lines.push(format!("Title: {}", entry.title));
                lines.push(format!("Source: {} | {}", entry.source, entry.source_id));
                lines.push(format!("Locator: {}", entry.path));
                lines.push("Preview:".to_owned());
                let max_preview = height.saturating_sub(lines.len() + 1);
                lines.extend(
                    self.cached_body_lines(&entry.body, width.saturating_sub(1))
                        .into_iter()
                        .take(max_preview),
                );
            } else {
                lines.push("No entries found. Press / to search or l to list.".to_owned());
            }
        }
        lines
            .into_iter()
            .take(height.saturating_sub(1))
            .map(|line| {
                let safe = safe_line(&line);
                console::truncate_str(
                    &safe,
                    width.saturating_sub(1),
                    if width > 1 { "…" } else { "" },
                )
                .into_owned()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn safe_line(value: &str) -> String {
    let stripped = console::strip_ansi_codes(value);
    let clean: String = stripped
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    security::redact_sensitive(&clean)
}

fn body_lines(body: &str, width: usize) -> Vec<String> {
    let mut rows = Vec::new();
    for line in security::redact_sensitive(&console::strip_ansi_codes(body)).lines() {
        let mut row = String::new();
        let mut cells = 0;
        for c in safe_line(line).chars() {
            let cell_width = console::measure_text_width(c.encode_utf8(&mut [0; 4]));
            if cells + cell_width > width && !row.is_empty() {
                rows.push(std::mem::take(&mut row));
                cells = 0;
            }
            row.push(c);
            cells += cell_width;
        }
        rows.push(row);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, App) {
        let home = tempfile::tempdir().unwrap();
        let notes = home.path().join(".lbc/knowledge");
        std::fs::create_dir_all(&notes).unwrap();
        std::fs::write(
            notes.join("terminal.md"),
            "---\nid: terminal-fixture\ntitle: Zyxterminal fixture\n---\n# Zyxterminal\n\nA saved solution.\n",
        ).unwrap();
        let app = App::new(home.path().to_owned(), "en".to_owned()).unwrap();
        (home, app)
    }

    #[test]
    fn list_search_and_inspect_match_the_existing_core() {
        let (home, mut app) = fixture();
        let listed: Vec<_> = knowledge::load_all_documents(home.path())
            .unwrap()
            .documents
            .into_iter()
            .filter(|document| document.effective)
            .map(|document| document.source_id)
            .collect();
        assert_eq!(
            app.entries
                .iter()
                .map(|document| document.source_id.clone())
                .collect::<Vec<_>>(),
            listed
        );
        app.search("zyxterminal").unwrap();
        let expected: Vec<_> =
            knowledge::retrieval::retrieve_with_language(home.path(), "zyxterminal", "en")
                .unwrap()
                .results
                .into_iter()
                .filter(answer::is_adequate)
                .map(|result| result.source_id)
                .collect();
        assert_eq!(
            app.entries
                .iter()
                .map(|entry| entry.source_id.clone())
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(app.entries.len(), 1);
        let preview = app.render(100, 24);
        for value in [
            "Title: Zyxterminal fixture",
            "Source: project",
            "Preview:",
            "A saved solution.",
        ] {
            assert!(preview.contains(value), "{preview}");
        }
        app.handle(Key::Enter, 8, 99).unwrap();
        let inspected = knowledge::inspect_entry("project:terminal-fixture", home.path()).unwrap();
        assert_eq!(app.inspected.as_ref().unwrap().body, inspected.body);
        assert!(app.render(100, 24).contains("Inspect"));
        app.handle(Key::Escape, 8, 99).unwrap();
        assert!(app.inspected.is_none());
        assert_eq!(app.query, "zyxterminal");
    }

    #[test]
    fn navigation_empty_results_and_failed_search_keep_valid_state() {
        let (_home, mut app) = fixture();
        app.handle(Key::ArrowUp, 8, 99).unwrap();
        assert_eq!(app.selected, 0);
        app.handle(Key::End, 8, 99).unwrap();
        assert_eq!(app.selected, app.entries.len() - 1);
        app.handle(Key::ArrowDown, 8, 99).unwrap();
        assert_eq!(app.selected, app.entries.len() - 1);
        app.handle(Key::PageUp, 8, 99).unwrap();
        assert_eq!(app.selected, app.entries.len().saturating_sub(9));
        app.search("zyxterminal").unwrap();
        assert!(
            app.search(&"a".repeat(knowledge::retrieval::MAX_QUERY_BYTES + 1))
                .is_err()
        );
        assert_eq!(app.query, "zyxterminal");
        assert_eq!(app.entries.len(), 1);
        app.search("zzzzzznonexistentterminalquery").unwrap();
        assert!(app.entries.is_empty());
        assert!(app.render(100, 24).contains("No entries found"));
        for key in [Key::Enter, Key::ArrowDown, Key::End] {
            app.handle(key, 8, 99).unwrap();
        }
        assert_eq!(app.selected, 0);
        assert!(app.inspected.is_none());
        app.handle(Key::Char('l'), 8, 99).unwrap();
        assert!(!app.entries.is_empty());
        assert!(app.query.is_empty());
    }

    #[test]
    fn query_input_handles_unicode_cancellation_limits_and_quit() {
        let (_home, mut app) = fixture();
        app.handle(Key::Char('/'), 8, 99).unwrap();
        for c in "qภาษา".chars() {
            assert!(app.handle(Key::Char(c), 8, 99).unwrap());
        }
        app.handle(Key::Backspace, 8, 99).unwrap();
        assert_eq!(app.editing.as_deref(), Some("qภาษ"));
        app.handle(Key::Escape, 8, 99).unwrap();
        assert!(app.editing.is_none());
        app.editing = Some("a".repeat(knowledge::retrieval::MAX_QUERY_BYTES - 1));
        app.handle(Key::Char('ก'), 8, 99).unwrap();
        assert_eq!(
            app.editing.as_ref().unwrap().len(),
            knowledge::retrieval::MAX_QUERY_BYTES - 1
        );
        assert!(app.message.contains("8 KB"));
        app.editing = Some("zyxterminal".to_owned());
        app.handle(Key::Enter, 8, 99).unwrap();
        assert_eq!(app.entries.len(), 1);
        app.handle(Key::Char('/'), 8, 99).unwrap();
        assert!(!app.handle(Key::CtrlC, 8, 99).unwrap());
        app.editing = None;
        assert!(!app.handle(Key::Char('q'), 8, 99).unwrap());
    }

    #[test]
    fn frames_fit_small_terminals_and_never_render_secrets_or_controls() {
        let (_home, mut app) = fixture();
        app.search("zyxterminal").unwrap();
        app.entries[0].title = "Title\r\n\x1b[2JInjected".to_owned();
        app.entries[0].body =
            "password=fixture-secret\n\x1b]0;malicious title\x07Text\nคำแนะนำ".to_owned();
        for (width, height) in [(1, 1), (1, 5), (30, 5), (60, 16), (100, 24)] {
            let frame = app.render(width, height);
            assert!(frame.lines().count() < height);
            assert!(!frame.contains("fixture-secret"), "{frame}");
            assert!(!frame.contains('\x1b'));
            assert!(!frame.chars().any(|c| c.is_control() && c != '\n'));
            assert!(
                frame
                    .lines()
                    .all(|line| console::measure_text_width(line) < width)
            );
        }
        assert!(!safe_line("pass\x1b[31mword=fixture-secret").contains("fixture-secret"));
        let body =
            "-----BEGIN \x1b[31mPRIVATE KEY-----\nprivate-fixture\n-----END PRIVATE KEY-----";
        assert!(!body_lines(body, 80).join("\n").contains("private-fixture"));
    }

    #[test]
    fn inspect_end_reaches_the_end_of_a_long_markdown_line() {
        let (_home, mut app) = fixture();
        app.search("zyxterminal").unwrap();
        let mut entry = app.entries[0].clone();
        entry.body = format!("{}VISIBLE-END", "คำแนะนำ solution ".repeat(50));
        app.inspected = Some(entry);
        app.handle(Key::End, 5, 49).unwrap();
        let frame = app.render(50, 14);
        assert!(frame.contains("VISIBLE-END"), "{frame}");
    }

    #[test]
    fn widening_inspect_clamps_the_offset_before_scrolling_up() {
        let (_home, mut app) = fixture();
        let mut entry = app.entries[0].clone();
        entry.body = "x".repeat(10_000);
        app.inspected = Some(entry);
        app.handle(Key::End, 5, 39).unwrap();
        let new_last = body_lines(&app.inspected.as_ref().unwrap().body, 99).len() - 5;
        assert!(app.offset > new_last);
        app.handle(Key::ArrowUp, 5, 99).unwrap();
        assert_eq!(app.offset, new_last - 1);
        app.handle(Key::PageUp, 5, 99).unwrap();
        assert_eq!(app.offset, new_last - 6);
    }
}
