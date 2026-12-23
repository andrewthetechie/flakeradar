//! Admin Audit routes and CSV export.

// Rust guideline compliant 2026-07-21

use crate::refusals;
use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};

use flakeradar_core::auth::{AuditEventListOut, AuditOutcome, AuditReadListOut};
use flakeradar_db::audit::{self, AuditFilter, AuditRecord};

use super::{ApiQuery, AppState, AuditQuery, Auth, CsvAuditQuery, RouteResult, admin};

/// Lists Audit entries.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(get, path = "/api/admin/audit", tag = "admin", responses((status = 200, body = AuditEventListOut)),
    security(("session" = []))
)]
pub async fn list_audit(
    State(state): State<AppState>,
    auth: Auth,
    ApiQuery(query): ApiQuery<AuditQuery>,
) -> RouteResult<Json<AuditEventListOut>> {
    admin(&state, &auth, "audit.export", None).await?;
    refusals::flush(&state, true).await;
    let filter = query.filters.filter()?;
    let (limit, offset) = query.bounds();
    let (items, total) = audit::list_events(state.pool(), &filter, limit, offset).await?;
    Ok(Json(AuditEventListOut { items, total }))
}

/// Lists daily read counts.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(get, path = "/api/admin/audit/reads", tag = "admin", responses((status = 200, body = AuditReadListOut)),
    security(("session" = []))
)]
pub async fn list_audit_reads(
    State(state): State<AppState>,
    auth: Auth,
    ApiQuery(query): ApiQuery<AuditQuery>,
) -> RouteResult<Json<AuditReadListOut>> {
    admin(&state, &auth, "audit.export", None).await?;
    let filter = query.filters.filter()?;
    let (limit, offset) = query.bounds();
    let (items, total) = audit::list_reads(state.pool(), &filter, limit, offset).await?;
    Ok(Json(AuditReadListOut { items, total }))
}

/// Exports Audit entries as CSV with spreadsheet formula cells escaped.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(get, path = "/api/admin/audit.csv", tag = "admin", responses((status = 200, body = String, content_type = "text/csv")),
    security(("session" = []))
)]
pub async fn export_audit_csv(
    State(state): State<AppState>,
    auth: Auth,
    ApiQuery(query): ApiQuery<CsvAuditQuery>,
) -> RouteResult<Response> {
    admin(&state, &auth, "audit.export", None).await?;
    refusals::flush(&state, true).await;
    let filter = query.filters.filter()?;
    audit::record(
        state.pool(),
        AuditRecord {
            caller: &auth.caller,
            ip: auth.client_ip.as_deref(),
            action: "audit.export",
            repo: filter.repo.as_deref(),
            target: None,
            outcome: AuditOutcome::Ok,
            detail: None,
            at: state.clock().now(),
        },
    )
    .await?;
    let initial = CsvState {
        pool: state.pool().clone(),
        filter,
        after: None,
        first: true,
        done: false,
    };
    let stream = futures_util::stream::unfold(initial, |mut csv| async move {
        if csv.done {
            return None;
        }
        let mut out = String::new();
        if csv.first {
            out.push_str(
                "id,at,caller_kind,caller_id,caller_name,client_name,secret_id,action,repo,target,outcome,ip,detail\n",
            );
            csv.first = false;
        }
        let batch = match audit::list_events_batch(&csv.pool, &csv.filter, csv.after, 500).await {
            Ok(batch) => batch,
            Err(error) => {
                csv.done = true;
                return Some((Err(std::io::Error::other(error.to_string())), csv));
            }
        };
        if batch.is_empty() {
            csv.done = true;
        } else {
            let full_page = batch.len() >= 500;
            let mut next_after = None;
            for item in batch {
                next_after = Some((item.at, item.id));
                out.push_str(&csv_row(&item));
            }
            csv.after = next_after;
            if !full_page {
                csv.done = true;
            }
        }
        Some((Ok::<_, std::io::Error>(axum::body::Bytes::from(out)), csv))
    });
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"audit.csv\"",
            ),
        ],
        Body::from_stream(stream),
    )
        .into_response())
}

/// The paging state of the Audit CSV stream.
struct CsvState {
    pool: sea_orm::DatabaseConnection,
    filter: AuditFilter,
    after: Option<(DateTime<Utc>, i64)>,
    first: bool,
    done: bool,
}
/// One Audit entry as a CSV line.
fn csv_row(item: &flakeradar_core::auth::AuditEventOut) -> String {
    let cells = [
        item.id.to_string(),
        item.at.to_rfc3339(),
        item.caller_kind.as_str().to_owned(),
        item.caller_id.map_or_default(|id| id.to_string()),
        item.caller_name.clone(),
        item.client_name.clone().unwrap_or_default(),
        item.secret_id.map_or_default(|id| id.to_string()),
        item.action.clone(),
        item.repo.clone().unwrap_or_default(),
        item.target.clone().unwrap_or_default(),
        item.outcome.as_str().to_owned(),
        item.ip.clone().unwrap_or_default(),
        item.detail
            .clone()
            .map_or_default(|detail| detail.to_string()),
    ];
    let line: Vec<String> = cells.iter().map(|cell| csv_cell(cell)).collect();
    format!("{}\n", line.join(","))
}
/// One CSV cell, quoted and with a leading formula character escaped.
fn csv_cell(text: &str) -> String {
    let escaped = if text.starts_with(['=', '+', '-', '@']) {
        format!("'{text}")
    } else {
        text.to_owned()
    };
    if escaped.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", escaped.replace('"', "\"\""))
    } else {
        escaped
    }
}
#[cfg(test)]
mod tests {
    use super::csv_cell;
    use crate::routes::accounts::parse_bound;

    #[test]
    fn a_formula_cell_is_prefixed_with_an_apostrophe() {
        assert_eq!(csv_cell("=cmd"), "'=cmd");
        assert_eq!(csv_cell("+1"), "'+1");
        assert_eq!(csv_cell("-1"), "'-1");
        assert_eq!(csv_cell("@x"), "'@x");
        assert_eq!(csv_cell("plain"), "plain");
        assert_eq!(csv_cell("a,b"), "\"a,b\"");
        assert_eq!(csv_cell("a\"b"), "\"a\"\"b\"");
    }

    #[test]
    fn a_day_bound_covers_the_whole_day() {
        let start = parse_bound("2026-07-21", false).expect("a day");
        let end = parse_bound("2026-07-21", true).expect("a day");
        assert_eq!(start.to_rfc3339(), "2026-07-21T00:00:00+00:00");
        assert!(end > start);
        let _ = parse_bound("nope", false).expect_err("a bad bound is refused");
    }
}
