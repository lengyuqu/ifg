//! Byte-bounded pages over an already evaluated, stably ordered set of facts.
//! Cursors never hold paths or evidence. A new observation time alone is not a change.
use crate::batch::run_record::hash;
use crate::error::AppError;
use serde_json::{json, Value};

const MAX_LINE: usize = 8192;

fn oversized() -> AppError {
    AppError::Usage("COMPACT_TOO_LARGE: narrow the scope or read the full report".into())
}

fn changed() -> AppError {
    AppError::Usage("COMPACT_CURSOR_INVALID: check the scope and restart at the first page".into())
}

fn length(v: &Value) -> usize {
    v.to_string().len()
}

fn token(offset: usize, state: &str) -> String {
    format!(
        "v1.{offset}.{}",
        hash(format!("{offset}:{state}").as_bytes())
    )
}

pub(crate) fn page(
    mut header: Value,
    key: &str,
    rows: Vec<Value>,
    cursor: Option<&str>,
) -> Result<Value, AppError> {
    let fields = header.as_object_mut().ok_or_else(oversized)?;
    let observed = fields.remove("observed_at");
    let total = rows.len();
    // Include the entire projection, even rows not on this page. A disappearing
    // blocker or a changed selection invalidates continuation on the old view.
    let state = hash(&serde_json::to_vec(&(&header, key, &rows)).map_err(|_| oversized())?);
    let start = match cursor {
        None => 0,
        Some(raw) => {
            let offset = raw
                .split('.')
                .nth(1)
                .and_then(|n| n.parse::<usize>().ok())
                .filter(|n| *n > 0 && *n < total)
                .ok_or_else(changed)?;
            if raw != token(offset, &state) {
                return Err(changed());
            }
            offset
        }
    };
    if let Some(at) = observed {
        header["observed_at"] = at;
    }
    header[key] = json!([]);
    // Account for the newline, commas, and the exact size of the next cursor.
    let base = length(&header) + 1;
    let mut used = 0;
    let mut selected = Vec::new();
    let mut meta = json!({"total":total,"remaining":0,"next_cursor":null});
    for (index, row) in rows.into_iter().enumerate().skip(start) {
        let end = index + 1;
        let next = (end < total).then(|| token(end, &state));
        let candidate = json!({"total":total,"remaining":total-end,"next_cursor":next});
        used += length(&row) + usize::from(!selected.is_empty());
        if base + used + r#","page":"#.len() + length(&candidate) > MAX_LINE {
            if selected.is_empty() {
                return Err(oversized());
            }
            break;
        }
        selected.push(row);
        meta = candidate;
    }
    header["page"] = meta;
    header[key] = Value::Array(selected);
    if length(&header) + 1 > MAX_LINE {
        return Err(oversized());
    }
    Ok(header)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_bound_utf8_and_reject_changes_even_outside_current_page() {
        let rows = (0..200)
            .map(|i| json!({"id":i,"reason":"异常换行\n".repeat(8)}))
            .collect::<Vec<_>>();
        let mut header = json!({"schema":"example/1","batch_id":"id","observed_at":"now"});
        let first = page(header.clone(), "items", rows.clone(), None).unwrap();
        let cursor = first["page"]["next_cursor"].as_str().unwrap();
        let mut changed_rows = rows.clone();
        changed_rows[199]["reason"] = json!("diff");
        assert!(page(header.clone(), "items", changed_rows, Some(cursor)).is_err());
        assert!(page(header.clone(), "other", rows.clone(), Some(cursor)).is_err());
        assert!(page(header.clone(), "items", rows.clone(), Some("v1.1.bad")).is_err());
        header["observed_at"] = json!("new");
        let mut received = vec![];
        let mut result = first;
        loop {
            assert!(length(&result) < MAX_LINE);
            received.extend_from_slice(result["items"].as_array().unwrap());
            assert_eq!(result["page"]["remaining"], rows.len() - received.len());
            let Some(cursor) = result["page"]["next_cursor"].as_str() else {
                break;
            };
            result = page(header.clone(), "items", rows.clone(), Some(cursor)).unwrap();
        }
        assert_eq!(received, rows);
    }

    #[test]
    fn empty_and_oversized_results_are_explicit() {
        let empty = page(json!({}), "pending", vec![], None).unwrap();
        assert_eq!(
            empty["page"],
            json!({"total":0,"remaining":0,"next_cursor":null})
        );
        assert!(page(json!({"id":"x".repeat(MAX_LINE)}), "pending", vec![], None).is_err());
        assert!(page(
            json!({}),
            "pending",
            vec![json!("x".repeat(MAX_LINE))],
            None
        )
        .is_err());
    }
}
