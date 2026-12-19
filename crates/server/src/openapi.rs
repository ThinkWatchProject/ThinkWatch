use utoipa::OpenApi;
use utoipa_swagger_ui::SwaggerUi;

use crate::handlers::{
    access_logs::{AccessLogEntry, AccessLogsResponse},
    admin::{SuperAdminIds, UpdateCasSettingRequest, UpdateSettingsRequest},
    analytics::{
        AnalyticsFilterOptions, AnalyticsKeyOption, ApiKeyUsageSummary, CostBreakdown, CostItem,
        CostStats, CostTotals, UsageRow, UsageStats,
    },
    api_keys::{ForceRevokeRequest, PolicyScopeResponse, UpdateKeyRequest},
    app_logs::{AppLogEntryResponse, AppLogsResponse},
    auth::{ChangePasswordRequest, DisableTotpRequest, TotpSetupResponse, TotpVerifyRequest},
    dashboard::{
        DashboardLayout, DashboardLive, DashboardStats, LiveLogRow, ProviderHealth, ProviderKind,
        RpmBucket, TopActiveUserRow, TopActiveUsersResponse, WsTicketResponse,
    },
    gateway_info::GatewayInfo,
    gateway_logs::{GatewayLogBodyResponse, GatewayLogEntry, GatewayLogsResponse},
    limits::{
        CapListResponse, CapRow, CapUsage, RuleListResponse, RuleRow, RuleUsage, UpsertCapRequest,
        UpsertRuleRequest, UsageResponse,
    },
    limits_bulk::{
        BulkApplyCapRequest, BulkApplyResponse, BulkApplyRuleRequest, BulkIdsOutcome,
        BulkIdsRequest, BulkIdsResponse, BulkOutcome, SubjectRef,
    },
    log_forwarders::{CreateForwarderRequest, TestResult, UpdateForwarderRequest},
    mcp_logs::{McpLogBodyResponse, McpLogEntry, McpLogsResponse},
    mcp_servers::{
        BulkDeleteMcpServersRequest, BulkDeleteMcpServersResponse, BulkDeleteSkip,
        UpdateMcpServerRequest,
    },
    mcp_tools::McpToolListResponse,
    models::{
        BatchWeightUpdate, BatchWeightsRequest, CreateModelRequest, RouteHistoryBucket,
        RouteHistoryResponse, UpdateModelRequest,
    },
    providers::{
        TestProviderConfig, TestProviderRequest, TestProviderResponse, UpdateProviderRequest,
    },
    roles::{
        CreateRoleRequest, PermissionDef, RoleHistoryResponse, RoleMember, RoleMembersResponse,
        RoleResponse, RolesListResponse, UpdateRoleRequest,
    },
    setup::{AdminSetup, SetupInitRequest, SetupInitResponse, SetupStatusResponse},
    teams::{AddMemberRequest, CreateTeamRequest, TeamMemberRow, TeamWithCount, UpdateTeamRequest},
    user_limits::{
        EffectiveCap, EffectiveRule, LimitsAuditEvent, LimitsDashboard, ResetCounterRequest,
        ResetCounterResponse, UsageDay,
    },
};
use crate::services::mcp_tool_repository::McpToolRow;
use crate::services::model_repository::ModelRow;
use crate::services::team_repository::Team;

/// OpenAPI document covering the ThinkWatch console API (port 3001).
///
/// Authentication: all protected endpoints accept either:
/// - `Authorization: Bearer <jwt>` — issued by `/api/auth/login` or `/api/auth/refresh`
/// - `Authorization: Bearer tw-<key>` — a `tw-` prefixed API key with the `console` surface
///
/// JWT tokens are also delivered / consumed via httpOnly cookies (`access_token`,
/// `refresh_token`) for the browser flow; the Bearer header scheme covers the
/// programmatic / CLI case and is what Swagger UI uses.
#[derive(OpenApi)]
#[openapi(
    info(
        title = "ThinkWatch Console API",
        version = "1.0.0",
        description = "Management API for the ThinkWatch AI gateway platform. Runs on port 3001.",
        contact(name = "ThinkWatch", url = "https://thinkwat.ch"),
    ),
    paths(
        // Auth
        crate::handlers::auth::login,
        crate::handlers::auth::register,
        crate::handlers::auth::refresh,
        crate::handlers::auth::logout,
        crate::handlers::auth::me,
        crate::handlers::auth::change_password,
        crate::handlers::auth::delete_account,
        crate::handlers::auth::revoke_sessions,
        crate::handlers::auth::totp_setup,
        crate::handlers::auth::totp_verify_setup,
        crate::handlers::auth::totp_disable,
        crate::handlers::auth::totp_status,
        // API Keys
        crate::handlers::api_keys::list_keys,
        crate::handlers::api_keys::create_key,
        crate::handlers::api_keys::get_key,
        crate::handlers::api_keys::update_key,
        crate::handlers::api_keys::revoke_key,
        crate::handlers::api_keys::rotate_key,
        crate::handlers::api_keys::force_revoke_key,
        crate::handlers::api_keys::list_expiring_keys,
        crate::handlers::api_keys::list_cost_centers,
        crate::handlers::api_keys::get_policy_scope,
        crate::handlers::usage_license::get_usage_license,
        crate::handlers::trace::get_trace,
        crate::handlers::webhook_outbox::list_outbox,
        crate::handlers::webhook_outbox::outbox_counts,
        crate::handlers::webhook_outbox::delete_outbox_row,
        crate::handlers::webhook_outbox::retry_outbox_row,
        // Setup
        crate::handlers::setup::setup_status,
        crate::handlers::setup::setup_initialize,
        // Users
        crate::handlers::admin::list_users,
        crate::handlers::admin::create_user,
        crate::handlers::admin::update_user,
        crate::handlers::admin::delete_user,
        crate::handlers::admin::force_logout_user,
        crate::handlers::admin::reset_user_password,
        crate::handlers::admin::list_super_admin_ids,
        // Settings
        crate::handlers::admin::get_system_settings,
        crate::handlers::admin::get_oidc_settings,
        crate::handlers::admin::toggle_oidc_active,
        crate::handlers::admin::update_oidc_draft,
        crate::handlers::admin::delete_oidc_draft,
        crate::handlers::admin::discover_oidc_draft,
        crate::handlers::admin::start_oidc_test_login,
        crate::handlers::admin::activate_oidc_draft,
        crate::handlers::admin::get_audit_settings,
        crate::handlers::admin::get_all_settings,
        crate::handlers::admin::get_settings_by_category,
        crate::handlers::admin::update_settings,
        crate::handlers::admin::get_security,
        crate::handlers::admin::test_security,
        crate::handlers::admin::list_exceptions,
        crate::handlers::admin::add_exception,
        crate::handlers::admin::remove_exception,
        // Teams
        crate::handlers::teams::list_teams,
        crate::handlers::teams::get_team,
        crate::handlers::teams::create_team,
        crate::handlers::teams::update_team,
        crate::handlers::teams::delete_team,
        crate::handlers::teams::list_members,
        crate::handlers::teams::add_member,
        crate::handlers::teams::remove_member,
        // Roles & Permissions
        crate::handlers::roles::list_roles,
        crate::handlers::roles::create_role,
        crate::handlers::roles::update_role,
        crate::handlers::roles::reset_role,
        crate::handlers::roles::delete_role,
        crate::handlers::roles::list_role_members,
        crate::handlers::roles::list_permissions,
        crate::handlers::roles::list_role_history,
        // Providers
        crate::handlers::providers::list_providers,
        crate::handlers::providers::create_provider,
        crate::handlers::providers::get_provider,
        crate::handlers::providers::update_provider,
        crate::handlers::providers::delete_provider,
        crate::handlers::providers::test_provider,
        // Models
        crate::handlers::models::list_models,
        crate::handlers::models::create_model,
        crate::handlers::models::update_model,
        crate::handlers::models::delete_model,
        crate::handlers::models::batch_update_route_weights,
        crate::handlers::models::get_route_history,
        crate::handlers::admin::get_model_discovery,
        crate::handlers::admin::update_model_discovery,
        crate::handlers::admin::get_model_web_tools,
        crate::handlers::admin::update_model_web_tools,
        // Rate Limits & Budgets
        crate::handlers::limits::list_rules,
        crate::handlers::limits::upsert_rule,
        crate::handlers::limits::delete_rule,
        crate::handlers::limits::list_caps,
        crate::handlers::limits::upsert_cap,
        crate::handlers::limits::delete_cap,
        crate::handlers::limits::get_usage,
        crate::handlers::limits_bulk::bulk_apply_rule,
        crate::handlers::limits_bulk::bulk_apply_cap,
        crate::handlers::limits_bulk::bulk_disable_rules,
        crate::handlers::limits_bulk::bulk_delete_rules,
        crate::handlers::limits_bulk::bulk_disable_caps,
        crate::handlers::limits_bulk::bulk_delete_caps,
        crate::handlers::user_limits::get_limits_dashboard,
        crate::handlers::user_limits::reset_user_counter,
        // Analytics
        crate::handlers::analytics::list_analytics_keys,
        crate::handlers::analytics::list_key_usage_summary,
        crate::handlers::analytics::list_analytics_filters,
        crate::handlers::analytics::statistics::statistics,
        crate::handlers::analytics::get_usage_stats,
        crate::handlers::analytics::get_usage,
        crate::handlers::analytics::get_cost_stats,
        crate::handlers::analytics::get_costs,
        // Dashboard
        crate::handlers::dashboard::get_dashboard_stats,
        crate::handlers::dashboard::get_dashboard_live,
        crate::handlers::dashboard::get_top_active_users,
        crate::handlers::dashboard::create_dashboard_ws_ticket,
        crate::handlers::dashboard::get_dashboard_layout,
        crate::handlers::dashboard::put_dashboard_layout,
        // Gateway
        crate::handlers::gateway_info::get_gateway_info,
        // Audit & Logs
        crate::handlers::audit::list_audit_logs,
        crate::handlers::gateway_logs::list_gateway_logs,
        crate::handlers::gateway_logs::get_gateway_log_body,
        crate::handlers::mcp_logs::list_mcp_logs,
        crate::handlers::mcp_logs::get_mcp_log_body,
        crate::handlers::access_logs::list_access_logs,
        crate::handlers::app_logs::list_app_logs,
        // MCP
        crate::handlers::mcp_servers::list_servers,
        crate::handlers::mcp_servers::create_server,
        crate::handlers::mcp_servers::get_server,
        crate::handlers::mcp_servers::update_server,
        crate::handlers::mcp_servers::delete_server,
        crate::handlers::mcp_servers::bulk_delete_servers,
        crate::handlers::mcp_tools::list_tools,
        crate::handlers::mcp_tools::discover_tools,
        // Log Forwarders
        crate::handlers::log_forwarders::list_forwarders,
        crate::handlers::log_forwarders::create_forwarder,
        crate::handlers::log_forwarders::update_forwarder,
        crate::handlers::log_forwarders::delete_forwarder,
        crate::handlers::log_forwarders::toggle_forwarder,
        crate::handlers::log_forwarders::reset_stats,
        crate::handlers::log_forwarders::test_forwarder,
    ),
    components(
        schemas(
            // Auth
            ChangePasswordRequest, DisableTotpRequest, TotpSetupResponse, TotpVerifyRequest,
            think_watch_common::dto::PowChallengeRequest,
            think_watch_common::dto::PowChallengeResponse,
            think_watch_common::dto::PowSolution,
            // API Keys
            UpdateKeyRequest,
            ForceRevokeRequest,
            PolicyScopeResponse,
            // Setup
            AdminSetup, SetupInitRequest, SetupInitResponse, SetupStatusResponse,
            // Teams
            Team, TeamWithCount, CreateTeamRequest, UpdateTeamRequest, TeamMemberRow, AddMemberRequest,
            // Roles
            RoleResponse, RolesListResponse, CreateRoleRequest, UpdateRoleRequest,
            PermissionDef, RoleMember, RoleMembersResponse, RoleHistoryResponse,
            // Providers
            UpdateProviderRequest, TestProviderRequest, TestProviderConfig, TestProviderResponse,
            // Models
            ModelRow, CreateModelRequest, UpdateModelRequest,
            BatchWeightUpdate, BatchWeightsRequest,
            RouteHistoryBucket, RouteHistoryResponse,
            // Limits
            RuleRow, RuleListResponse, UpsertRuleRequest, RuleUsage,
            CapRow, CapListResponse, UpsertCapRequest, CapUsage, UsageResponse,
            // Limits — bulk
            BulkApplyRuleRequest, BulkApplyCapRequest, BulkApplyResponse, BulkOutcome,
            BulkIdsRequest, BulkIdsResponse, BulkIdsOutcome, SubjectRef,
            // Limits — per-user dashboard
            LimitsDashboard, EffectiveRule, EffectiveCap, UsageDay, LimitsAuditEvent,
            ResetCounterRequest, ResetCounterResponse,
            // Analytics
            crate::handlers::analytics::statistics::StatisticsRow,
            AnalyticsKeyOption, ApiKeyUsageSummary, AnalyticsFilterOptions, UsageStats, UsageRow, CostStats, CostBreakdown, CostItem, CostTotals,
            // Dashboard
            DashboardStats, ProviderKind, ProviderHealth, RpmBucket, LiveLogRow,
            TopActiveUserRow, TopActiveUsersResponse, DashboardLive, WsTicketResponse,
            DashboardLayout,
            // Gateway
            GatewayInfo,
            // Logs
            GatewayLogEntry, GatewayLogsResponse, GatewayLogBodyResponse,
            McpLogEntry, McpLogsResponse, McpLogBodyResponse,
            McpToolRow, McpToolListResponse,
            AccessLogEntry, AccessLogsResponse,
            AppLogEntryResponse, AppLogsResponse,
            // MCP
            UpdateMcpServerRequest,
            BulkDeleteMcpServersRequest, BulkDeleteMcpServersResponse, BulkDeleteSkip,
            // Log Forwarders
            CreateForwarderRequest, UpdateForwarderRequest, TestResult,
            // Settings
            UpdateSettingsRequest,
            UpdateCasSettingRequest,
            // OIDC wizard
            crate::handlers::admin::OidcSettingsResponse,
            crate::handlers::admin::OidcActiveSnapshot,
            crate::handlers::admin::OidcDraftSnapshot,
            crate::handlers::admin::OidcTestResult,
            crate::handlers::admin::UpdateOidcDraftRequest,
            crate::handlers::admin::StartOidcTestLoginResponse,
            crate::handlers::admin::DisableOidcRequest,
            // Admin users (quorum companion)
            SuperAdminIds,
        )
    ),
    tags(
        (name = "Auth",          description = "Login, registration, refresh, logout, TOTP 2FA"),
        (name = "API Keys",      description = "API key lifecycle: create, list, rotate, revoke"),
        (name = "Setup",         description = "One-time platform initialization"),
        (name = "Users",         description = "User management (admin only)"),
        (name = "Settings",      description = "System, OIDC, audit and request-guard settings"),
        (name = "Teams",         description = "Team management and membership"),
        (name = "Roles",         description = "RBAC role definitions and assignments"),
        (name = "Providers",     description = "AI provider configuration (OpenAI, Anthropic, …)"),
        (name = "Models",        description = "Model catalog and pricing configuration"),
        (name = "Limits",        description = "Per-key / per-team rate limits and spend budgets"),
        (name = "Analytics",     description = "Usage and cost analytics"),
        (name = "Dashboard",     description = "Real-time dashboard stats and live log stream"),
        (name = "Audit Logs",    description = "Platform audit trail"),
        (name = "Gateway",       description = "Where clients reach the gateway"),
        (name = "Gateway Logs",  description = "AI gateway request logs"),
        (name = "MCP Logs",      description = "MCP tool call logs"),
        (name = "System Logs",   description = "Platform, access, and application logs"),
        (name = "MCP Servers",   description = "MCP server registration and tool discovery"),
        (name = "MCP Tools",     description = "MCP tool listing"),
        (name = "Log Forwarders", description = "External log forwarding destinations"),
    ),
    security(
        ("bearerAuth" = [])
    ),
    modifiers(&SecurityAddon),
)]
pub struct ApiDoc;

/// Registers the global `bearerAuth` HTTP security scheme.
/// Both JWT access tokens and `tw-` console API keys use the same
/// `Authorization: Bearer <credential>` header.
struct SecurityAddon;

impl utoipa::Modify for SecurityAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        if let Some(components) = openapi.components.as_mut() {
            use utoipa::openapi::security::{HttpAuthScheme, HttpBuilder, SecurityScheme};
            // Register three aliases for the same HTTP-Bearer scheme.
            // Handler annotations across the codebase reference all
            // three names (`bearer_token` × 74, `BearerAuth` × 38,
            // `bearerAuth` × 0 today). Previously only `bearerAuth`
            // was registered, so OpenAPI 3.1 consumers (Swagger UI's
            // Authorize button included) saw "no auth required" for
            // every documented endpoint because no `security` ref
            // resolved. Rather than rename 112 call sites, register
            // the names that are already in use as aliases.
            let scheme = SecurityScheme::Http(
                HttpBuilder::new()
                    .scheme(HttpAuthScheme::Bearer)
                    .bearer_format("JWT or tw- API key")
                    .build(),
            );
            components.add_security_scheme("bearer_token", scheme.clone());
            components.add_security_scheme("BearerAuth", scheme.clone());
            components.add_security_scheme("bearerAuth", scheme);
        }
    }
}

/// Returns an Axum router that exposes:
/// - `GET /api/openapi.json` — raw OpenAPI 3.1 spec (machine-readable)
/// - `GET /api/docs`         — Swagger UI (browser-friendly)
pub fn openapi_router() -> axum::Router<crate::app::AppState> {
    let spec = ApiDoc::openapi();
    axum::Router::new().merge(SwaggerUi::new("/api/docs").url("/api/openapi.json", spec))
}

/// Middleware that restricts the Swagger UI (`/api/docs/*`) to iframe-only access.
///
/// Browsers set `Sec-Fetch-Dest: document` when the user navigates to a URL
/// directly. When the same URL is loaded inside an `<iframe>` the value is
/// `iframe`. We reject `document` requests so the UI cannot be opened as a
/// standalone page — it must be embedded in the admin console.
///
/// The JSON spec (`/api/openapi.json`) is excluded from this check so that
/// external tooling (curl, code generators) can still fetch the spec.
///
/// Non-browser clients (curl, Postman) do not send `Sec-Fetch-Dest` at all
/// and are left unaffected.
pub async fn iframe_only(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;

    if request.uri().path().starts_with("/api/docs") {
        let dest = request
            .headers()
            .get("sec-fetch-dest")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if dest == "document" {
            return axum::http::StatusCode::FORBIDDEN.into_response();
        }
    }
    next.run(request).await
}
