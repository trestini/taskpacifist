use taskpacifist_api::Config;
use taskpacifist_cli::client::ApiClient;
use taskpacifist_cli::parse::{extract_rc_overrides, hook_command_name, parse_args_with_config};

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(err) = run(args).await {
        if err.raw {
            eprintln!("{}", err.message);
        } else {
            eprintln!("taskpacifist: {err}");
        }
        std::process::exit(err.exit_code);
    }
}

fn parse_bool(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off" | "n" | "f"
    )
}

fn new_session_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    format!("{}-{nanos}", std::process::id())
}

async fn run(args: Vec<String>) -> Result<(), taskpacifist_cli::CliError> {
    if taskpacifist_cli::server_cmd::is_server_command(&args) {
        return taskpacifist_cli::server_cmd::run(&args[1..]).await;
    }
    let client = ApiClient::from_env()?;
    let raw_args = args.clone();
    let (_, overrides) = extract_rc_overrides(args.clone());
    let rc: Vec<(&str, String)> = overrides
        .iter()
        .map(|(key, value)| ("rc", format!("{key}={value}")))
        .collect();
    let config = client
        .request_json::<Config>("GET", "/config", &rc, None, &[])
        .await
        .ok()
        .map(|(config, _)| config.values);
    let parsed =
        parse_args_with_config(args, config.as_ref()).map_err(taskpacifist_cli::CliError::usage)?;
    let hooks_enabled = config
        .as_ref()
        .map(|values| {
            values
                .get("hooks")
                .map(|value| parse_bool(value))
                .unwrap_or(true)
        })
        .unwrap_or(false);
    let mut session_started = false;
    if hooks_enabled {
        let session_id = new_session_id();
        let command = hook_command_name(&parsed.command, &parsed.command_args);
        let args_string = std::iter::once("task".to_string())
            .chain(raw_args.iter().cloned())
            .collect::<Vec<_>>()
            .join(" ");
        client.set_hook_context(Some(session_id), Some(command), Some(args_string));
        if let Err(err) = client.start_hook_session(&rc).await {
            let feedback = client.take_feedback();
            for line in feedback {
                eprintln!("{line}");
            }
            client.clear_hook_context();
            return Err(err);
        }
        session_started = true;
    }

    let mut result = taskpacifist_cli::commands::run(&client, parsed).await;
    if session_started {
        let exit_result = client.finish_hook_session(&rc).await;
        client.clear_hook_context();
        if let Err(err) = exit_result
            && result.is_ok()
        {
            result = Err(err);
        }
    }
    let feedback = client.take_feedback();
    for line in feedback {
        eprintln!("{line}");
    }
    result
}
