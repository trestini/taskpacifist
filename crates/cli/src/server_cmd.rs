use crate::CliError;

pub const SERVER_HELP: &str = "Usage: tp server [options]\n\n\
Start the Taskpacifist HTTP server.\n\n\
Options:\n  \
--addr <ADDR>          Listen address (env: TASKPACIFIST_ADDR, default 127.0.0.1:8080)\n  \
--db <PATH>            Database path (env: TASKPACIFIST_DB, default taskpacifist.db)\n  \
--timezone <TZ>        Default timezone (env: TASKPACIFIST_TIMEZONE, default UTC)\n  \
--token <TOKEN>        Bearer token for the default profile (repeatable)\n  \
--tokens <LIST>        Comma-separated token[:profile] entries (repeatable)\n  \
--backup-dir <DIR>     Directory for startup database backups\n  \
--backup-keep <N>      Number of startup backups to retain (default: 5)\n  \
-h, --help             Show this help";

pub fn is_server_command(args: &[String]) -> bool {
    args.first().map(|arg| arg == "server").unwrap_or(false)
        && (args.len() == 1 || args[1].starts_with('-'))
}

#[cfg(feature = "server")]
pub async fn run(args: &[String]) -> Result<(), CliError> {
    use taskpacifist_server::server::{ServerOptions, run_server};

    let mut options = ServerOptions::from_env();
    let mut token_args: Vec<(String, String)> = Vec::new();
    let mut saw_token_flag = false;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        match name {
            "-h" | "--help" => {
                println!("{SERVER_HELP}");
                return Ok(());
            }
            "--addr" | "--db" | "--timezone" | "--token" | "--tokens" | "--backup-dir"
            | "--backup-keep" => {
                let value = match inline_value {
                    Some(value) => value,
                    None => {
                        index += 1;
                        args.get(index).cloned().ok_or_else(|| {
                            CliError::usage(format!("Option {name} requires a value."))
                        })?
                    }
                };
                match name {
                    "--addr" => options.addr = value,
                    "--db" => options.db_path = value,
                    "--timezone" => options.timezone = value,
                    "--token" => {
                        saw_token_flag = true;
                        let value = value.trim();
                        if !value.is_empty() {
                            token_args.push((value.to_string(), "default".to_string()));
                        }
                    }
                    "--tokens" => {
                        saw_token_flag = true;
                        token_args.extend(parse_token_list(&value));
                    }
                    "--backup-dir" => {
                        let trimmed = value.trim();
                        options.backup_dir = if trimmed.is_empty() {
                            None
                        } else {
                            Some(trimmed.to_string())
                        };
                    }
                    "--backup-keep" => {
                        let keep = value.trim().parse::<usize>().map_err(|_| {
                            CliError::usage(format!("Invalid value for --backup-keep: {value}"))
                        })?;
                        options.backup_keep = keep;
                    }
                    _ => unreachable!(),
                }
            }
            other => {
                return Err(CliError::usage(format!(
                    "Unknown server option: {other}\n\n{SERVER_HELP}"
                )));
            }
        }
        index += 1;
    }
    if saw_token_flag {
        let mut tokens = std::collections::HashMap::new();
        for (token, profile) in token_args {
            tokens.insert(token, profile);
        }
        options.tokens = tokens;
    }
    run_server(options)
        .await
        .map_err(|err| CliError::new(err.to_string()))
}

#[cfg(feature = "server")]
fn parse_token_list(list: &str) -> Vec<(String, String)> {
    let mut tokens = std::collections::HashMap::new();
    taskpacifist_server::server::merge_tokens(&mut tokens, list);
    tokens.into_iter().collect()
}

#[cfg(not(feature = "server"))]
pub async fn run(_args: &[String]) -> Result<(), CliError> {
    Err(CliError::usage(
        "This build of tp does not include the server. Rebuild with the `server` feature enabled.",
    ))
}

#[cfg(all(test, feature = "server"))]
mod tests {
    use super::*;

    #[test]
    fn detects_server_command_without_stealing_filters() {
        assert!(is_server_command(&["server".to_string()]));
        assert!(is_server_command(&[
            "server".to_string(),
            "--help".to_string()
        ]));
        assert!(!is_server_command(&[
            "server".to_string(),
            "list".to_string()
        ]));
        assert!(!is_server_command(&["list".to_string()]));
    }
}
