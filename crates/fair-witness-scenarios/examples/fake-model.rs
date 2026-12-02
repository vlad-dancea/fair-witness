use std::io::Write;

use anyhow::{Context, Result, bail};
use fair_witness_core::testing::{fake_model, one_token, tool_call};
use serde_json::{Value, json};

fn main() -> Result<()> {
    let replies = std::env::args()
        .skip(1)
        .map(|argument| reply(&argument))
        .collect::<Result<Vec<_>>>()?;
    if replies.is_empty() {
        bail!("name the replies in order: models, check or a verdict as a JSON object");
    }
    let (url, server) = fake_model(replies);
    println!("{url}");
    std::io::stdout().flush()?;
    for (head, _) in server.join().expect("the fake model panicked") {
        eprintln!("{}", head.lines().next().unwrap_or_default());
    }
    Ok(())
}

fn reply(argument: &str) -> Result<Value> {
    Ok(match argument {
        "models" => json!({ "object": "list", "data": [{ "id": "fake", "object": "model" }] }),
        "check" => one_token(),
        verdict => tool_call(
            "report_verdict",
            serde_json::from_str(verdict)
                .with_context(|| format!("{verdict:?} is neither models, check nor JSON"))?,
        ),
    })
}
