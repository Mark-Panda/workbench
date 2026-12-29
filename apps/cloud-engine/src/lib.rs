pub mod config;
pub mod error;
pub mod infra;
pub mod modules;

use std::sync::Arc;

use axum::extract::State;
use axum::http::header::{
    AUTHORIZATION, CONTENT_RANGE, CONTENT_TYPE, ETAG, IF_MATCH, IF_NONE_MATCH, RANGE,
};
use axum::http::{HeaderName, HeaderValue, Method, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use shared_protocol::ApiSuccess;
use sqlx::PgPool;
use tower_http::cors::CorsLayer;
use tower_http::request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer};
use tower_http::trace::TraceLayer;

use crate::config::AppConfig;
use crate::infra::clock::{Clock, SystemClock};
use crate::infra::events::EventBus;
use crate::infra::mail::MailDelivery;
use crate::infra::storage::ObjectStorage;
use crate::modules::agent_ops::service::AgentOpsService;
use crate::modules::ai_hub::service::AiHubService;
use crate::modules::authz::service::AuthzService;
use crate::modules::delivery::service::DeliveryService;
use crate::modules::device_agent::planner::{
    DeterministicStubDevicePlanner, DeviceAgentPlanner, LiveMultimodalDevicePlanner,
};
use crate::modules::device_agent::service::DeviceAgentService;
use crate::modules::edge::devices::DeviceInventoryService;
use crate::modules::edge::leases::DeviceLeaseService;
use crate::modules::edge::service::EdgeAgentService;
use crate::modules::feishu_bot::service::PersonalFeishuBotService;
use crate::modules::identity::service::IdentityService;
use crate::modules::memories::service::MemoryService;
use crate::modules::models::service::ModelManagementService;
use crate::modules::requirements::case_edit_agent::{
    CaseEditAgent, LiveCaseEditAgent, StubCaseEditAgent,
};
use crate::modules::requirements::connectors::{
    CloudDraftAgent, FeishuBaseClient, FeishuDocxClient, StubCloudDraftAgent, StubFeishuBaseClient,
    StubFeishuDocxClient,
};
use crate::modules::requirements::feishu_live::{
    FeishuAuthClient, LiveFeishuBaseClient, LiveFeishuDocxClient,
};
use crate::modules::requirements::llm_live::LiveCloudDraftAgent;
use crate::modules::requirements::service::RequirementsService;
use crate::modules::test_runs::healer::{
    LiveWebStepHealer, StubWebStepHealer, WebStepHealer,
};
use crate::modules::test_runs::service::TestRunService;
use crate::modules::workspace::service::WorkspaceSummaryService;

#[derive(Clone)]
pub struct AppState {
    pub config: AppConfig,
    pub pool: PgPool,
    pub storage: ObjectStorage,
    pub events: EventBus,
    pub clock: Arc<dyn Clock>,
    pub identity: IdentityService,
    pub authz: AuthzService,
    pub requirements: RequirementsService,
    pub delivery: DeliveryService,
    pub edge_agents: EdgeAgentService,
    pub devices: DeviceInventoryService,
    pub leases: DeviceLeaseService,
    pub device_agent: DeviceAgentService,
    pub feishu_bot: PersonalFeishuBotService,
    pub models: ModelManagementService,
    pub memories: MemoryService,
    pub ai_hub: AiHubService,
    pub agent_ops: AgentOpsService,
    pub workspace: WorkspaceSummaryService,
    pub test_runs: TestRunService,
    pub feishu_connector_mode: &'static str,
    pub llm_connector_mode: &'static str,
}

impl AppState {
    pub fn new(
        config: AppConfig,
        pool: PgPool,
        storage: ObjectStorage,
        events: EventBus,
        mail: Arc<dyn MailDelivery>,
    ) -> Self {
        Self::new_with_clock(config, pool, storage, events, mail, Arc::new(SystemClock))
    }

    pub fn new_with_clock(
        config: AppConfig,
        pool: PgPool,
        storage: ObjectStorage,
        events: EventBus,
        mail: Arc<dyn MailDelivery>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        struct ResolvedFeishuConnectors {
            docx: Arc<dyn FeishuDocxClient>,
            base: Arc<dyn FeishuBaseClient>,
            mode: &'static str,
            default_base_target: Option<(String, String)>,
        }

        let resolved_feishu = match config.resolve_feishu_live() {
            Ok(Some(live_cfg)) => {
                let auth = FeishuAuthClient::new(&live_cfg)
                    .expect("failed to build live feishu auth client");
                let target = config
                    .feishu_pilot_base_app_token
                    .clone()
                    .zip(config.feishu_pilot_base_table_id.clone());
                ResolvedFeishuConnectors {
                    docx: Arc::new(LiveFeishuDocxClient::new(auth.clone())),
                    base: Arc::new(LiveFeishuBaseClient::new(auth)),
                    mode: "live",
                    default_base_target: target,
                }
            }
            Ok(None) => ResolvedFeishuConnectors {
                docx: Arc::new(StubFeishuDocxClient::default()),
                base: Arc::new(StubFeishuBaseClient::default()),
                mode: "stub",
                default_base_target: Some((
                    "app_pilot_base".to_string(),
                    "tbl_pilot_cases".to_string(),
                )),
            },
            Err(err) => panic!("invalid feishu connector config: {err}"),
        };

        let (draft_agent, llm_mode): (Arc<dyn CloudDraftAgent>, &'static str) =
            match config.resolve_llm_live() {
                Ok(Some(live_cfg)) => (
                    Arc::new(
                        LiveCloudDraftAgent::new(&live_cfg)
                            .expect("failed to build live cloud draft llm client"),
                    ),
                    "live",
                ),
                Ok(None) => (Arc::new(StubCloudDraftAgent::default()), "stub"),
                Err(err) => panic!("invalid llm connector config: {err}"),
            };
        let case_edit_agent: Arc<dyn CaseEditAgent> = match config.resolve_llm_live() {
            Ok(Some(live_cfg)) => Arc::new(
                LiveCaseEditAgent::new(&live_cfg)
                    .expect("failed to build live case edit llm client"),
            ),
            Ok(None) => Arc::new(StubCaseEditAgent),
            Err(err) => panic!("invalid llm connector config: {err}"),
        };
        let web_healer: Arc<dyn WebStepHealer> = match config.resolve_llm_live() {
            Ok(Some(live_cfg)) => Arc::new(
                LiveWebStepHealer::new(&live_cfg)
                    .expect("failed to build live web step healer"),
            ),
            Ok(None) => Arc::new(StubWebStepHealer),
            Err(err) => panic!("invalid llm connector config: {err}"),
        };

        let mut state = Self::new_with_connectors(
            config,
            pool,
            storage,
            events,
            mail,
            clock,
            resolved_feishu.docx,
            draft_agent,
            resolved_feishu.base,
        );
        state.feishu_connector_mode = resolved_feishu.mode;
        state.llm_connector_mode = llm_mode;
        state.requirements = state
            .requirements
            .with_default_base_target(resolved_feishu.default_base_target)
            .with_case_edit_agent(case_edit_agent);
        state.test_runs = state.test_runs.with_web_healer(web_healer);
        state
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_connectors(
        config: AppConfig,
        pool: PgPool,
        storage: ObjectStorage,
        events: EventBus,
        mail: Arc<dyn MailDelivery>,
        clock: Arc<dyn Clock>,
        docx: Arc<dyn FeishuDocxClient>,
        draft_agent: Arc<dyn CloudDraftAgent>,
        base: Arc<dyn FeishuBaseClient>,
    ) -> Self {
        let identity = IdentityService::new(pool.clone(), config.clone(), mail.clone());
        let authz = AuthzService::new(pool.clone(), events.clone(), mail);
        let requirements = RequirementsService::new(
            pool.clone(),
            authz.clone(),
            clock.clone(),
            docx,
            draft_agent,
            base,
        );
        let delivery = DeliveryService::new(pool.clone(), authz.clone(), clock.clone());
        let edge_agents = EdgeAgentService::new(pool.clone(), authz.clone(), events.clone());
        let devices = DeviceInventoryService::new(pool.clone(), authz.clone(), clock.clone());
        let leases = DeviceLeaseService::new(
            pool.clone(),
            config.clone(),
            authz.clone(),
            storage.clone(),
            events.clone(),
            clock.clone(),
        );
        let device_planner: Arc<dyn DeviceAgentPlanner> = match config.resolve_llm_live() {
            Ok(Some(live_cfg)) => Arc::new(
                LiveMultimodalDevicePlanner::new(&live_cfg)
                    .expect("failed creating live multimodal device planner"),
            ),
            _ => Arc::new(DeterministicStubDevicePlanner),
        };
        let memories =
            MemoryService::new(pool.clone(), config.clone(), authz.clone(), clock.clone());
        let feishu_bot = PersonalFeishuBotService::new(
            pool.clone(),
            config.clone(),
            authz.clone(),
            clock.clone(),
        );
        let device_agent = DeviceAgentService::new(
            pool.clone(),
            config.clone(),
            authz.clone(),
            storage.clone(),
            leases.clone(),
            clock.clone(),
            device_planner,
        )
        .with_memories(memories.clone())
        .with_feishu_bot(feishu_bot.clone());
        let models =
            ModelManagementService::new(pool.clone(), config.clone(), authz.clone(), clock.clone());
        let ai_hub = AiHubService::new(pool.clone(), config.clone(), authz.clone(), clock.clone())
            .with_memories(memories.clone());
        let agent_ops =
            AgentOpsService::new(pool.clone(), config.clone(), authz.clone(), clock.clone())
                .with_memories(memories.clone())
                .with_feishu_bot(feishu_bot.clone());
        feishu_bot.set_approval_handler(Arc::new(agent_ops.clone()));
        let requirements = requirements.with_agent_ops(agent_ops.clone());
        let workspace = WorkspaceSummaryService::new(pool.clone(), authz.clone());
        let test_runs = TestRunService::new(
            pool.clone(),
            config.clone(),
            authz.clone(),
            storage.clone(),
            events.clone(),
            clock.clone(),
        )
        .with_requirements(requirements.clone());
        Self {
            config,
            pool,
            storage,
            events,
            clock,
            identity,
            authz,
            requirements,
            delivery,
            edge_agents,
            devices,
            leases,
            device_agent,
            feishu_bot,
            models,
            memories,
            ai_hub,
            agent_ops,
            workspace,
            test_runs,
            feishu_connector_mode: "custom",
            llm_connector_mode: "custom",
        }
    }
}

#[derive(Debug, Serialize)]
struct HealthDto {
    status: &'static str,
    role: &'static str,
    postgres: bool,
    redis: bool,
    feishu_connector: &'static str,
    llm_connector: &'static str,
    llm_model_configured: bool,
}

pub fn build_api_router(state: AppState) -> Router {
    let api_v1 = Router::new()
        .merge(modules::identity::http::routes())
        .merge(modules::authz::http::routes())
        .merge(modules::requirements::http::routes())
        .merge(modules::delivery::http::routes())
        .merge(modules::edge::http::routes())
        .merge(modules::device_agent::http::routes())
        .merge(modules::feishu_bot::http::routes())
        .merge(modules::models::http::routes())
        .merge(modules::memories::http::routes())
        .merge(modules::ai_hub::http::routes())
        .merge(modules::agent_ops::http::routes())
        .merge(modules::workspace::http::routes())
        .merge(modules::test_runs::http::routes());

    let x_request_id = HeaderName::from_static("x-request-id");
    let cors_origins = [
        HeaderValue::from_static("http://127.0.0.1:5173"),
        HeaderValue::from_static("http://localhost:5173"),
        HeaderValue::from_static("http://127.0.0.1:5174"),
        HeaderValue::from_static("http://localhost:5174"),
        HeaderValue::from_static("http://127.0.0.1:18088"),
        HeaderValue::from_static("http://localhost:18088"),
        HeaderValue::from_static("http://tauri.localhost"),
        HeaderValue::from_static("tauri://localhost"),
    ];
    let cors = CorsLayer::new()
        .allow_origin(cors_origins)
        .allow_credentials(true)
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([
            AUTHORIZATION,
            CONTENT_TYPE,
            IF_MATCH,
            IF_NONE_MATCH,
            RANGE,
            HeaderName::from_static("x-tenant-id"),
            HeaderName::from_static("x-project-id"),
            HeaderName::from_static("x-api-key"),
            HeaderName::from_static("idempotency-key"),
            HeaderName::from_static("last-event-id"),
        ])
        .expose_headers([ETAG, CONTENT_RANGE, x_request_id.clone()]);

    Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .nest("/api/v1", api_v1)
        .layer(cors)
        .layer(PropagateRequestIdLayer::new(x_request_id.clone()))
        .layer(SetRequestIdLayer::new(x_request_id, MakeRequestUuid))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

async fn healthz(State(state): State<AppState>) -> Json<ApiSuccess<HealthDto>> {
    Json(ApiSuccess::ok(
        format!("req_{}", ulid::Ulid::generate()),
        HealthDto {
            status: "ok",
            role: "api-orchestrator",
            postgres: true,
            redis: true,
            feishu_connector: state.feishu_connector_mode,
            llm_connector: state.llm_connector_mode,
            llm_model_configured: state.config.llm_model.is_some(),
        },
    ))
}

async fn readyz(State(state): State<AppState>) -> (StatusCode, Json<ApiSuccess<HealthDto>>) {
    let pg_ok = sqlx::query_scalar::<_, i32>("SELECT 1")
        .fetch_one(&state.pool)
        .await
        .is_ok();
    let redis_ok = state.events.ping_redis().await;
    let status = if pg_ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        Json(ApiSuccess::ok(
            format!("req_{}", ulid::Ulid::generate()),
            HealthDto {
                status: if pg_ok { "ready" } else { "degraded" },
                role: "api-orchestrator",
                postgres: pg_ok,
                redis: redis_ok,
                feishu_connector: state.feishu_connector_mode,
                llm_connector: state.llm_connector_mode,
                llm_model_configured: state.config.llm_model.is_some(),
            },
        )),
    )
}
