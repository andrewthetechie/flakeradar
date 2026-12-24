//! The OpenAPI document, the Redoc page and the browser bundle it loads.
//!
//! The document is generated from the routes at compile time, so it cannot fall
//! behind them: a route added without a `#[utoipa::path]` is missing here and
//! fails the test that compares the two. `/docs` renders it with Redoc, whose
//! browser bundle is vendored into the binary, so viewing the docs needs no
//! network beyond this instance.

// Rust guideline compliant 2026-07-21

use axum::Json;
use axum::Router;
use axum::http::{HeaderValue, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use flakeradar_core::{
    account::{
        AuthStateOut, AuthWarningOut, GroupMappingListOut, GroupMappingPreviewIn,
        GroupMappingPreviewOut, GroupMappingRuleIn, GroupMappingRuleOut, GroupMappingSaveOut,
        GroupMappingUpdateIn, LinkPreviewBody, LinkPreviewOut, LoginOut, LoginRefusedOut, MeOut,
        OidcStartBody, OidcStartOut, ProviderLoginOut, RecoveryCodesOut, SessionListOut,
        SessionOut, TotpStartOut, UserLinkOut,
    },
    auth::{
        AccessLevel, ApiTokenCreatedOut, ApiTokenListOut, ApiTokenOut, ApiTokenSecretOut,
        AuditEventListOut, AuditEventOut, AuditOutcome, AuditReadCountOut, AuditReadListOut,
        CallerKind, TokenStatus, UserListOut, UserOut,
    },
    dto::AcknowledgeIn,
    dto::CiRunFailedJobOut,
    dto::CiRunFailuresOut,
    dto::CiRunTestFailureOut,
    dto::DeletedCountsOut,
    dto::ExecutionOut,
    dto::ExplainingJobOut,
    dto::ExplainingTestOut,
    dto::HistoryOut,
    dto::IngestAccepted,
    dto::IssueLinkIn,
    dto::JobExecutionOut,
    dto::JobHistoryOut,
    dto::JobOut,
    dto::JobPage,
    dto::JobResultIn,
    dto::JobSummaryOut,
    dto::LocSegment,
    dto::LocationOut,
    dto::PipelineReportIn,
    dto::ProjectDeleteOut,
    dto::ProjectOut,
    dto::QuarantineIn,
    dto::QuarantineItem,
    dto::ReadinessOut,
    dto::RepoAssignmentIn,
    dto::RepoAssignmentListOut,
    dto::RepoAssignmentOut,
    dto::RepoDeleteOut,
    dto::RepoOut,
    dto::ReportCountsOut,
    dto::ReportOut,
    dto::ReportSummaryOut,
    dto::RunnerStatOut,
    dto::ScorePointOut,
    dto::SummaryOut,
    dto::TestJobLinkOut,
    dto::TestOut,
    dto::TestPage,
    dto::TrackerCreateIn,
    dto::TrackerCredentialIn,
    dto::TrackerListOut,
    dto::TrackerOut,
    dto::TrackerPatchIn,
    dto::TrackerTestOut,
    dto::ValidationIssue,
    federated::LoginMethod,
    model::JobStatus,
    oauth::{
        AuthorizeClientOut, AuthorizeOut, DecisionOut, McpAccess, McpClientListOut, McpClientOut,
    },
};
use utoipa::openapi::OpenApi as OpenApiDocument;
use utoipa::openapi::security::{ApiKey, ApiKeyValue, HttpAuthScheme, HttpBuilder, SecurityScheme};
use utoipa::{Modify, OpenApi};
use utoipa_redoc::Redoc;

use crate::app::AppState;
use crate::routes::accounts::CreateUserBody;
use crate::routes::ops::{self, HealthOut};
use crate::routes::{
    account, accounts, admin, admin_repos, admin_trackers, issues, login, oauth, oidc, reads,
    reports, telemetry,
};
use crate::telemetry::browser::Batch;

/// Where the browser bundle is served from, under `/docs`.
pub const REDOC_SCRIPT_PATH: &str = "/docs/redoc.standalone.js";

/// The Redoc browser bundle, embedded in the binary.
///
/// A release binary carries it, so `/docs` works on an instance with no outbound
/// network; `assets/README.md` records the pinned version and its digest.
pub const REDOC_SCRIPT: &[u8] = include_bytes!("../assets/redoc.standalone.js");

/// The HTTP API, as served at `/openapi.json`.
#[derive(Debug, OpenApi)]
#[openapi(
    info(title = "FlakeRadar", version = env!("CARGO_PKG_VERSION")),
    modifiers(&SecuritySchemes),
    paths(
        ops::health,
        ops::ready,
        ops::metrics,
        reports::ingest,
        reports::ingest_pipeline,
        reports::summary,
        reports::list_reports,
        reports::get_report,
        reports::retry_report,
        reports::delete_report,
        reads::repos,
        reads::tests,
        reads::test_summary,
        reads::test_history,
        reads::quarantine_test,
        reads::acknowledge_test,
        reads::quarantine,
        reads::jobs,
        reads::jobs_summary,
        reads::job_history,
        reads::acknowledge_job,
        reads::ci_run,
        issues::link_test,
        issues::unlink_test,
        issues::link_job,
        issues::unlink_job,
        admin::delete_repo,
        admin::delete_project,
        admin_trackers::list_trackers,
        admin_trackers::create_tracker,
        admin_trackers::get_tracker,
        admin_trackers::update_tracker,
        admin_trackers::replace_credential,
        admin_trackers::disable_tracker,
        admin_trackers::enable_tracker,
        admin_trackers::test_tracker,
        admin_trackers::delete_tracker,
        admin_repos::list_repo_assignments,
        admin_repos::assign_repo,
        login::auth_state,
        login::sign_in,
        login::second_step,
        login::captcha,
        login::logout,
        telemetry::browser_intake,
        oidc::link_preview,
        oidc::start,
        oidc::callback,
        account::change_password,
        account::totp_start,
        account::totp_confirm,
        account::totp_disable,
        account::sessions,
        account::end_session,
        account::activity,
        oauth::protected_resource,
        oauth::authorization_server,
        oauth::register,
        oauth::token,
        oauth::revoke,
        oauth::authorize,
        oauth::decide,
        oauth::mcp_clients,
        oauth::disconnect,
        accounts::admin_users::list_users,
        accounts::admin_users::create_user,
        accounts::admin_users::get_user,
        accounts::admin_users::update_user,
        accounts::admin_users::delete_user,
        accounts::admin_users::disable_user,
        accounts::admin_users::enable_user,
        accounts::admin_users::reset_password,
        accounts::admin_users::reset_totp,
        accounts::admin_users::create_user_link,
        accounts::admin_users::cancel_user_link,
        accounts::group_mappings::list_group_mappings,
        accounts::group_mappings::preview_group_mappings,
        accounts::group_mappings::save_group_mappings,
        accounts::admin_tokens::list_tokens,
        accounts::admin_tokens::create_token,
        accounts::admin_tokens::get_token,
        accounts::admin_tokens::update_token,
        accounts::admin_tokens::rotate_token,
        accounts::admin_tokens::revoke_token,
        accounts::admin_audit::list_audit,
        accounts::admin_audit::list_audit_reads,
        accounts::admin_audit::export_audit_csv
    ),
    components(schemas(
        AuthStateOut,
        AuthWarningOut,
        Batch,
        ProviderLoginOut,
        LoginOut,
        LoginRefusedOut,
        LinkPreviewBody,
        LinkPreviewOut,
        OidcStartBody,
        OidcStartOut,
        MeOut,
        UserLinkOut,
        LoginMethod,
        RecoveryCodesOut,
        SessionListOut,
        SessionOut,
        TotpStartOut,
        AuthorizeClientOut,
        McpAccess,
        AuthorizeOut,
        DecisionOut,
        McpClientOut,
        McpClientListOut,
        HealthOut,
        ReadinessOut,
        LocSegment,
        ValidationIssue,
        IngestAccepted,
        ReportOut,
        ReportSummaryOut,
        ReportCountsOut,
        PipelineReportIn,
        JobResultIn,
        JobStatus,
        ProjectOut,
        RepoOut,
        RepoAssignmentIn,
        RepoAssignmentListOut,
        RepoAssignmentOut,
        TrackerCreateIn,
        TrackerCredentialIn,
        TrackerListOut,
        TrackerOut,
        TrackerPatchIn,
        TrackerTestOut,
        DeletedCountsOut,
        RepoDeleteOut,
        ProjectDeleteOut,
        TestOut,
        TestPage,
        LocationOut,
        TestJobLinkOut,
        SummaryOut,
        ExecutionOut,
        ScorePointOut,
        HistoryOut,
        JobOut,
        JobPage,
        ExplainingTestOut,
        ExplainingJobOut,
        JobExecutionOut,
        RunnerStatOut,
        JobHistoryOut,
        JobSummaryOut,
        QuarantineIn,
        QuarantineItem,
        AcknowledgeIn,
        CiRunTestFailureOut,
        CiRunFailedJobOut,
        CiRunFailuresOut,
        IssueLinkIn,
        AccessLevel,
        CreateUserBody,
        GroupMappingListOut,
        GroupMappingPreviewIn,
        GroupMappingPreviewOut,
        GroupMappingRuleIn,
        GroupMappingRuleOut,
        GroupMappingSaveOut,
        GroupMappingUpdateIn,
        UserOut,
        UserListOut,
        ApiTokenSecretOut,
        ApiTokenOut,
        ApiTokenCreatedOut,
        ApiTokenListOut,
        TokenStatus,
        AuditEventOut,
        AuditEventListOut,
        AuditReadCountOut,
        AuditReadListOut,
        CallerKind,
        AuditOutcome
    ))
)]
pub struct ApiDoc;

/// Adds the three credential schemes every operation's security requirement names.
struct SecuritySchemes;

impl Modify for SecuritySchemes {
    fn modify(&self, openapi: &mut OpenApiDocument) {
        let components = openapi.components.get_or_insert_with(Default::default);
        components.add_security_scheme(
            "session",
            SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::with_description(
                "flakeradar_session",
                "A User session cookie (__Host- prefixed when PUBLIC_URL is https)",
            ))),
        );
        components.add_security_scheme(
            "api_token",
            SecurityScheme::ApiKey(ApiKey::Header(ApiKeyValue::with_description(
                "X-API-Key",
                "An API token secret",
            ))),
        );
        components.add_security_scheme(
            "bearer",
            SecurityScheme::Http(
                HttpBuilder::new()
                    .scheme(HttpAuthScheme::Bearer)
                    .bearer_format("API token or OAuth access token")
                    .build(),
            ),
        );
    }
}

/// The Content-Security-Policy for the Redoc API docs page.
///
/// Redoc's vendored bundle uses `new Function` for its global-object probe and
/// injects its styles and a small bootstrap script inline, so the docs page gets
/// its own policy with `unsafe-eval` and `unsafe-inline` while still loading only
/// this instance's scripts and styles. The bundle also renders its own logo from
/// `cdn.redoc.ly`, which `img-src` allows, so the page has no CSP violation while
/// its OpenAPI content stays local. Its content is the generated OpenAPI
/// document, not user data.
const DOCS_CSP: &str = "default-src 'self'; script-src 'self' 'unsafe-inline' 'unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob: https://cdn.redoc.ly; font-src 'self' data:; connect-src 'self'; worker-src 'self' blob:; object-src 'none'; base-uri 'self'; form-action 'self'; frame-ancestors 'none'";

/// The page `/docs` renders the API with.
///
/// `$spec` and `$config` are the two placeholders the renderer fills in: the
/// document to render and Redoc's own options. Every script and stylesheet
/// reference is a path on this instance; only the Redoc logo image comes from
/// its fixed CDN host, which [`DOCS_CSP`] permits.
const REDOC_HTML: &str = r#"<!DOCTYPE html>
<html lang="en">
  <head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1" />
    <title>FlakeRadar API</title>
    <style>
      body { margin: 0; padding: 0; }
    </style>
  </head>
  <body>
    <div id="redoc-container"></div>
    <script src="/docs/redoc.standalone.js"></script>
    <script>
      Redoc.init($spec, $config, document.getElementById("redoc-container"));
    </script>
  </body>
</html>
"#;

/// Adds the documentation routes to `router`.
pub fn router(router: Router<AppState>) -> Router<AppState> {
    router
        .route("/openapi.json", get(openapi))
        .route("/docs", get(redoc))
        .route("/docs/redoc.standalone.js", get(script))
}

/// The OpenAPI document.
pub async fn openapi() -> Json<OpenApiDocument> {
    Json(document())
}

/// The API document this build serves.
///
/// The title and the version come from the `OpenApi` derive, so the document
/// names the binary's own version without a second place to update.
#[must_use]
pub fn document() -> OpenApiDocument {
    ApiDoc::openapi()
}

/// The Redoc page.
pub async fn redoc() -> Response {
    let mut response = Html(
        Redoc::new("/openapi.json")
            .custom_html(REDOC_HTML)
            .to_html(),
    )
    .into_response();
    let _ = response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(DOCS_CSP),
    );
    response
}

/// The Redoc browser bundle.
pub async fn script() -> Response {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        REDOC_SCRIPT,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    //! The document and the page are checked without a server.

    use super::{REDOC_HTML, REDOC_SCRIPT, REDOC_SCRIPT_PATH, document};

    #[test]
    fn the_document_names_the_binary_and_its_version() {
        let document = document();
        assert_eq!(document.info.title, "FlakeRadar");
        assert_eq!(document.info.version, env!("CARGO_PKG_VERSION"));
        let paths: Vec<&str> = document.paths.paths.keys().map(String::as_str).collect();
        assert!(paths.contains(&"/api/health"), "{paths:?}");
        assert!(paths.contains(&"/api/health/ready"), "{paths:?}");
        assert!(paths.contains(&"/metrics"), "{paths:?}");
        assert!(paths.contains(&"/api/ingest"), "{paths:?}");
        assert!(paths.contains(&"/api/reports/summary"), "{paths:?}");
    }

    #[test]
    fn the_page_loads_the_bundle_from_this_instance() {
        let html = super::Redoc::new("/openapi.json")
            .custom_html(REDOC_HTML)
            .to_html();
        assert!(html.contains(REDOC_SCRIPT_PATH), "{html}");
        assert!(html.contains("\"/openapi.json\""), "{html}");
        // No CDN: the docs page works on an instance with no outbound network.
        assert!(!html.contains("http://"), "{html}");
        assert!(!html.contains("https://"), "{html}");
    }

    #[test]
    fn the_browser_bundle_is_embedded() {
        assert!(REDOC_SCRIPT.len() > 100_000);
        assert!(String::from_utf8_lossy(REDOC_SCRIPT).contains("Redoc"));
    }
}
