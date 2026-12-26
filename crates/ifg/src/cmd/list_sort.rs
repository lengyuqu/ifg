//! Order raw API rows without losing extra response fields. Validate each
//! requested key once and use ascending ID as the tie-breaker in either order.
use crate::{cli::ListOrder, error::AppError};
use serde_json::Value;

pub(super) fn by_field<K: Ord>(
    rows: &mut Vec<Value>,
    field: &str,
    order: ListOrder,
    parse: impl Fn(&Value) -> Option<K>,
) -> Result<(), AppError> {
    let mut keyed = Vec::with_capacity(rows.len());
    for row in rows.drain(..) {
        let key = parse(&row[field])
            .ok_or_else(|| AppError::Other(format!("missing or invalid {field} for sorting")))?;
        let id = row["id"]
            .as_i64()
            .ok_or_else(|| AppError::Other("missing ID for sorting".into()))?;
        keyed.push((key, id, row));
    }
    keyed.sort_unstable_by(|a, b| {
        let ordering = match order {
            ListOrder::Asc => a.0.cmp(&b.0),
            ListOrder::Desc => b.0.cmp(&a.0),
        };
        ordering.then_with(|| a.1.cmp(&b.1))
    });
    rows.extend(keyed.into_iter().map(|(_, _, row)| row));
    Ok(())
}

pub(super) fn by_time(
    rows: &mut Vec<Value>,
    field: &str,
    order: ListOrder,
) -> Result<(), AppError> {
    by_field(rows, field, order, |v| {
        crate::time::parse_rfc3339(v.as_str()?)
    })
}
