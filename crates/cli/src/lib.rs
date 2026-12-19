pub mod calc;
pub mod client;
pub mod commands;
pub mod parse;
pub mod render;
pub mod server_cmd;

use std::fmt;

#[derive(Debug)]
pub struct CliError {
    pub message: String,
    pub exit_code: i32,
    pub raw: bool,
}

impl CliError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            exit_code: 1,
            raw: true,
        }
    }

    pub fn usage(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            exit_code: 2,
            raw: true,
        }
    }

    pub fn hook(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            exit_code: 4,
            raw: true,
        }
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CliError {}

impl From<reqwest::Error> for CliError {
    fn from(value: reqwest::Error) -> Self {
        CliError::new(format!("HTTP request failed: {value}"))
    }
}

impl From<serde_json::Error> for CliError {
    fn from(value: serde_json::Error) -> Self {
        CliError::new(format!("JSON error: {value}"))
    }
}

impl From<std::io::Error> for CliError {
    fn from(value: std::io::Error) -> Self {
        CliError::new(format!("I/O error: {value}"))
    }
}
