//! Resolve one unambiguous set of inputs before the workflow can be dispatched.
use std::collections::BTreeMap;
use std::io::{self, IsTerminal, Read};
use std::sync::mpsc;
use std::time::Duration;

use serde::de::{Error, MapAccess, Visitor};
use serde::Deserializer;
use serde_json::Value;

use crate::cli::validate_workflow_input_name;
use crate::cmd::{read_input, strip_bom, MAX_INPUT_BYTES};
use crate::error::AppError;

type Inputs = BTreeMap<String, String>;

/// An unused pipe may still be waiting for its writer. A blocking stdin read
/// on the async executor (including tokio::io::stdin) could stall shutdown.
/// Require EOF rather than guessing that a slow producer has no inputs.
fn require_empty_stdin() -> Result<(), AppError> {
    if io::stdin().is_terminal() {
        return Ok(());
    }
    let (send, recv) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("workflow-stdin".into())
        .spawn(move || {
            let _ = send.send(io::stdin().read(&mut [0; 1]));
        })
        .map_err(|e| AppError::Io(format!("cannot check workflow stdin: {e}")))?;
    match recv.recv_timeout(Duration::from_millis(250)) {
        Ok(Ok(0)) => Ok(()),
        Ok(Err(e)) => Err(AppError::Io(format!("cannot check workflow stdin: {e}"))),
        _ => Err(AppError::Usage(
            "unexpected workflow stdin: use --inputs-json - or --field NAME=@- to read it, or close stdin; --json only formats output".into(),
        )),
    }
}

fn read(source: &str) -> Result<String, AppError> {
    if source == "-" && io::stdin().is_terminal() {
        return Err(AppError::Usage(
            "pipe the workflow input to stdin or pass a file".into(),
        ));
    }
    let text = read_input(source, "workflow")?;
    Ok(strip_bom(&text).to_string())
}

// A Value or Map would discard earlier occurrences before we could reject them.
struct InputsVisitor;

impl<'de> Visitor<'de> for InputsVisitor {
    type Value = Inputs;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a JSON object of named workflow inputs")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Inputs, A::Error> {
        let mut values = Inputs::new();
        while let Some(name) = map.next_key::<String>()? {
            validate_workflow_input_name(&name).map_err(A::Error::custom)?;
            if values.contains_key(&name) {
                return Err(A::Error::custom(format!(
                    "duplicate workflow input '{name}'"
                )));
            }
            let value = match map.next_value::<Value>()? {
                Value::String(s) => s,
                Value::Bool(b) => b.to_string(),
                Value::Number(n) => n.to_string(),
                _ => {
                    return Err(A::Error::custom(
                        "workflow inputs must be strings, booleans or numbers",
                    ))
                }
            };
            values.insert(name, value);
        }
        Ok(values)
    }
}

pub(super) fn collect(
    raw: &[(String, String)],
    fields: &[(String, String)],
    json: Option<&str>,
) -> Result<Inputs, AppError> {
    let stdin_count =
        fields.iter().filter(|(_, v)| v == "@-").count() + usize::from(json == Some("-"));
    if stdin_count > 1 {
        return Err(AppError::Usage(
            "only one workflow input may read stdin".into(),
        ));
    }
    if stdin_count == 0 {
        require_empty_stdin()?;
    }
    if let Some(source) = json {
        let text = read(source)?;
        let mut de = serde_json::Deserializer::from_str(&text);
        return de
            .deserialize_map(InputsVisitor)
            .and_then(|values| {
                de.end()?;
                Ok(values)
            })
            .map_err(|e| AppError::Usage(format!("invalid --inputs-json: {e}")));
    }
    let mut values = Inputs::new();
    let mut bytes = 0;
    for ((name, value), expand) in raw
        .iter()
        .map(|p| (p, false))
        .chain(fields.iter().map(|p| (p, true)))
    {
        if values.contains_key(name) {
            return Err(AppError::Usage(format!(
                "duplicate workflow input '{name}'"
            )));
        }
        let text = match (expand, value.strip_prefix('@')) {
            (true, Some("")) => {
                return Err(AppError::Usage(
                    "--field NAME=@ requires a file path or -".into(),
                ))
            }
            (true, Some(file)) => read(file)?,
            _ => value.clone(),
        };
        bytes += text.len() as u64;
        if bytes > MAX_INPUT_BYTES {
            return Err(AppError::Usage(
                "combined workflow inputs exceed 16 MiB".into(),
            ));
        }
        values.insert(name.clone(), text);
    }
    Ok(values)
}
