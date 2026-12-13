use clap::builder::styling::{AnsiColor, Style};

pub const HEADING: Style = AnsiColor::Cyan.on_default().bold();
pub const PROMPT: Style = AnsiColor::Cyan.on_default();
pub const WARNING: Style = AnsiColor::Yellow.on_default();
pub const PENDING: Style = AnsiColor::Magenta.on_default();
pub const OLD: Style = AnsiColor::Red.on_default();
pub const ERROR: Style = OLD.bold();
pub const SUCCESS: Style = AnsiColor::Green.on_default();
