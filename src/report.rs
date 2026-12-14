use crate::style;
use clap::builder::styling::Style;
use serde::Serialize;
use serde_json::Value;
use std::{
    fmt,
    io::{self, Write},
};

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    Change,
    Compliant,
    Exempt,
    Blocked,
    Pending,
}

impl Status {
    fn style(self) -> Style {
        match self {
            Self::Change => style::WARNING,
            Self::Pending => style::PENDING,
            Self::Blocked => style::ERROR,
            Self::Compliant | Self::Exempt => Style::new(),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Change => "change",
            Self::Compliant => "compliant",
            Self::Exempt => "exempt",
            Self::Blocked => "blocked",
            Self::Pending => "pending PR",
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Row {
    pub field: String,
    pub current: Value,
    pub desired: Value,
    pub status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl Row {
    pub fn new(field: impl Into<String>, current: Value, desired: Value, status: Status) -> Self {
        Self {
            field: field.into(),
            current,
            desired,
            status,
            note: None,
        }
    }
    pub fn note(mut self, msg: impl Into<String>) -> Self {
        self.note = Some(msg.into());
        self
    }
    fn visible(&self) -> bool {
        matches!(
            self.status,
            Status::Change | Status::Pending | Status::Blocked
        )
    }
    pub fn blocker(field: &str, message: impl Into<String>) -> Self {
        Self::new(field, Value::Null, Value::Null, Status::Blocked).note(message)
    }
}

#[derive(Debug, Default)]
pub struct Diff {
    pub direct: Vec<Row>,
    pub proposals: Vec<Row>,
}

impl Diff {
    fn iter(&self) -> impl Iterator<Item = &Row> {
        self.direct.iter().chain(&self.proposals)
    }
}

#[derive(Debug, Serialize)]
pub struct RepoReport {
    pub repo: String,
    #[serde(serialize_with = "serialize_diff")]
    pub rows: Diff,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pull_request: Option<String>,
}

fn serialize_diff<S: serde::Serializer>(rows: &Diff, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(rows.iter().filter(|r| r.visible()))
}

impl RepoReport {
    pub fn has(&self, status: Status) -> bool {
        self.rows.iter().any(|row| row.status == status)
    }
}

pub fn print_to<'a>(
    mut w: impl Write,
    reports: impl Iterator<Item = &'a RepoReport>,
    json: bool,
) -> anyhow::Result<()> {
    let reports = reports.filter(|r| {
        r.execution.is_some_and(|s| s != "unchanged") || r.rows.iter().any(Row::visible)
    });
    if json {
        use serde::Serializer;
        serde_json::Serializer::pretty(&mut w).collect_seq(reports)?;
        writeln!(w)?;
    } else {
        let mut reports = reports.peekable();
        if reports.peek().is_none() {
            writeln!(w, "{ok}No differences.{ok:#}", ok = style::SUCCESS)?;
        }
        for r in reports {
            print_repo(&mut w, &r.repo, r.execution, r.rows.iter())?;
            if let Some(url) = &r.pull_request {
                writeln!(w, "  {url}")?;
            }
        }
    }
    Ok(())
}

// Escape untrusted display data, not the styles the renderer adds around it.
struct SingleLine<'a, T: ?Sized>(&'a T);

impl<T: fmt::Display + ?Sized> fmt::Display for SingleLine<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        struct Escaped<'a, 'b>(&'a mut fmt::Formatter<'b>);
        impl fmt::Write for Escaped<'_, '_> {
            fn write_str(&mut self, mut s: &str) -> fmt::Result {
                while let Some(i) =
                    s.find(|c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
                {
                    self.0.write_str(&s[..i])?;
                    let c = s[i..].chars().next().unwrap();
                    write!(self.0, "{}", c.escape_debug())?;
                    s = &s[i + c.len_utf8()..];
                }
                self.0.write_str(s)
            }
        }
        fmt::write(&mut Escaped(f), format_args!("{}", self.0))
    }
}

pub fn print_repo<'a>(
    mut w: impl Write,
    repo: &str,
    label: Option<&str>,
    rows: impl IntoIterator<Item = &'a Row>,
) -> anyhow::Result<()> {
    write!(w, "{heading}{repo}{heading:#}", heading = style::HEADING)?;
    if let Some(label) = label {
        write!(w, " [{label}]")?;
    }
    writeln!(w)?;
    for row in rows.into_iter().filter(|r| r.visible()) {
        let style = row.status.style();
        write!(
            w,
            "  {style}{:10}{style:#} {}",
            row.status.label(),
            SingleLine(&row.field)
        )?;
        if !row.current.is_null() || !row.desired.is_null() {
            write!(
                w,
                ": {old}{}{old:#} -> {new}{}{new:#}",
                SingleLine(&row.current),
                SingleLine(&row.desired),
                old = style::OLD,
                new = style::SUCCESS
            )?;
        }
        if let Some(note) = &row.note {
            write!(w, " ({})", SingleLine(note))?;
        }
        writeln!(w)?;
    }
    Ok(())
}

pub fn print<'a>(reports: impl Iterator<Item = &'a RepoReport>, json: bool) -> anyhow::Result<()> {
    if json {
        print_to(io::stdout().lock(), reports, true)
    } else {
        print_to(anstream::stdout().lock(), reports, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn untrusted_fields_values_and_notes_cannot_add_terminal_rows() -> anyhow::Result<()> {
        let row = Row::new(
            "labels.one\nforged\rname",
            Value::Null,
            json!("new\u{2028}line"),
            Status::Change,
        )
        .note("note\u{1b}[2K\u{85}next");
        let mut output = Vec::new();
        print_repo(
            anstream::AutoStream::never(&mut output),
            "org/repo",
            None,
            [&row],
        )?;
        let text = String::from_utf8(output)?;
        assert_eq!(text.lines().count(), 2);
        assert!(text.contains(r"labels.one\nforged\rname"));
        assert!(text.contains(r"new\u{2028}line"));
        assert!(text.contains(r"note\u{1b}[2K\u{85}next"));
        Ok(())
    }

    #[test]
    fn mixed_and_clean_reports_show_only_actionable_rows() -> anyhow::Result<()> {
        let clean = RepoReport {
            repo: "org/clean".into(),
            rows: Diff {
                direct: vec![Row::new(
                    "equal",
                    json!(true),
                    json!(true),
                    Status::Compliant,
                )],
                ..Diff::default()
            },
            execution: None,
            pull_request: None,
        };
        let mixed = RepoReport {
            repo: "org/mixed".into(),
            rows: Diff {
                direct: vec![
                    Row::new("ignored", Value::Null, json!(true), Status::Exempt),
                    Row::new("drift", json!(false), json!(true), Status::Change),
                    Row::blocker("branch", "unreadable"),
                ],
                proposals: vec![Row::new(
                    "funding",
                    json!("old"),
                    json!("new"),
                    Status::Pending,
                )],
            },
            execution: None,
            pull_request: Some("https://github.com/org/mixed/pull/7".into()),
        };
        for json in [false, true] {
            let mut output = Vec::new();
            print_to(&mut output, [&clean, &mixed].into_iter(), json)?;
            let s = String::from_utf8(output)?;
            for hidden in ["equal", "org/clean", "ignored"] {
                assert!(!s.contains(hidden));
            }
            if json {
                let data: Value = serde_json::from_str(&s)?;
                assert_eq!(
                    data[0]["pull_request"],
                    "https://github.com/org/mixed/pull/7"
                );
            } else {
                assert!(s
                    .lines()
                    .any(|line| line.trim() == "https://github.com/org/mixed/pull/7"));
            }
            for visible in ["org/mixed", "drift", "funding", "branch", "unreadable"] {
                assert!(s.contains(visible));
            }
            let mut output = Vec::new();
            print_to(
                anstream::AutoStream::never(&mut output),
                [&clean].into_iter(),
                json,
            )?;
            assert_eq!(
                String::from_utf8(output)?.trim(),
                if json { "[]" } else { "No differences." }
            );
        }
        Ok(())
    }
}
