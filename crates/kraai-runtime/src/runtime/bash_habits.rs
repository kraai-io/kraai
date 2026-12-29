use std::collections::BTreeMap;

use kraai_execution_types::ScriptProfileSnapshot;
use kraai_script_protocol::parse_script_input;
use kraai_types::{ScriptCall, ScriptRewrite};

use super::script_environment::script_environment;

/// Runs before anything records or runs the call, so history, the approval prompt, and the
/// execution all use the corrected script.
pub(super) async fn rewrite_script_call(
    mut call: ScriptCall,
    profile: Option<ScriptProfileSnapshot>,
    client: Option<&BTreeMap<String, String>>,
) -> ScriptCall {
    let Some(profile) = profile else {
        return call;
    };
    if call.arguments_error.is_some() {
        return call;
    }
    let Ok(script) = parse_script_input(&call.input) else {
        return call;
    };
    let Ok(source) = String::from_utf8(script.source) else {
        return call;
    };
    let Ok(environment) = script_environment(profile.environment, profile.path, client) else {
        return call;
    };
    let header_len = call.input.len().saturating_sub(source.len());
    let isolated = client.is_some();
    let rewritten = tokio::task::spawn_blocking(move || {
        let startup_files =
            kraai_nushell_runtime::startup_files(profile.nushell_startup, &environment, isolated)
                .ok()?;
        kraai_nushell_runtime::rewrite_bash_habits(&source, &profile.commands, &startup_files)
    })
    .await;
    match rewritten {
        Ok(Some(rewrite)) => {
            let header = call.input.get(..header_len).unwrap_or_default();
            let input = format!("{header}{}", rewrite.source);
            call.rewrite = Some(ScriptRewrite {
                original: std::mem::replace(&mut call.input, input),
                changes: rewrite.changes,
            });
        }
        Ok(None) => {}
        Err(error) => tracing::warn!(%error, "Rewriting bash syntax failed"),
    }
    call
}
