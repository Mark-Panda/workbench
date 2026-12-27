use std::sync::Arc;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{DateTime, Duration, Utc};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Sha256;
use shared_protocol::{DevicePrivacyHygienePolicy, TunnelControlEvent};
use sqlx::PgPool;

use crate::config::AppConfig;
use crate::error::AppError;
use crate::infra::clock::Clock;
use crate::infra::db::{run_in_tenant_tx, TenantScope};
use crate::infra::events::EventBus;
use crate::infra::storage::ObjectStorage;
use crate::modules::audit::{append_audit_log, NewAuditEntry};
use crate::modules::authz::domain::PermissionKey;
use crate::modules::authz::service::AuthzService;
use crate::modules::identity::domain::{sha256_hex, ActorContext};

type HmacSha256 = Hmac<Sha256>;

/// 投屏与控制 WSS 短时票据载荷（60s 有效；严禁在 URL 中传输长效 JWT，且投屏权限与控制租约严格分离）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ViewportTicketClaims {
    pub ticket_id: String,
    pub tenant_id: String,
    pub project_id: String,
    pub user_id: String,
    pub display_name: String,
    pub device_id: String,
    pub edge_agent_id: String,
    pub binding_generation: i64,
    pub authz_revision: i64,
    pub can_control: bool,
    pub lease_id: Option<String>,
    pub lease_epoch: Option<i64>,
    pub exp: i64,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub edge_ref: Option<String>,
}

pub fn sign_viewport_ticket(
    claims: &ViewportTicketClaims,
    secret: &str,
) -> Result<String, AppError> {
    let payload = serde_json::to_vec(claims)
        .map_err(|e| AppError::Internal(anyhow::anyhow!("ticket serialize failed: {e}")))?;
    let mut mac = HmacSha256::new_from_slice(format!("viewport:{secret}").as_bytes())
        .map_err(|e| AppError::Internal(anyhow::anyhow!("ticket hmac init failed: {e}")))?;
    mac.update(&payload);
    let sig = mac.finalize().into_bytes();
    Ok(format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(&payload),
        URL_SAFE_NO_PAD.encode(sig)
    ))
}

pub fn verify_viewport_ticket(
    raw: &str,
    secret: &str,
    now_unix: i64,
) -> Result<ViewportTicketClaims, AppError> {
    let (payload_b64, sig_b64) = raw.split_once('.').ok_or(AppError::AuthTokenExpired)?;
    let payload = URL_SAFE_NO_PAD
        .decode(payload_b64)
        .map_err(|_| AppError::AuthTokenExpired)?;
    let sig = URL_SAFE_NO_PAD
        .decode(sig_b64)
        .map_err(|_| AppError::AuthTokenExpired)?;
    let mut mac = HmacSha256::new_from_slice(format!("viewport:{secret}").as_bytes())
        .map_err(|e| AppError::Internal(anyhow::anyhow!("ticket hmac init failed: {e}")))?;
    mac.update(&payload);
    mac.verify_slice(&sig)
        .map_err(|_| AppError::AuthTokenExpired)?;
    let claims: ViewportTicketClaims =
        serde_json::from_slice(&payload).map_err(|_| AppError::AuthTokenExpired)?;
    if claims.exp < now_unix {
        return Err(AppError::AuthTokenExpired);
    }
    Ok(claims)
}

#[derive(Debug, Clone, Deserialize)]
pub struct AcquireLeaseRequest {
    #[serde(default = "default_lease_minutes")]
    pub duration_minutes: i64,
}

fn default_lease_minutes() -> i64 {
    30
}

#[derive(Debug, Clone, Deserialize)]
pub struct RenewLeaseRequest {
    #[serde(default = "default_lease_minutes")]
    pub extend_minutes: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ReleaseLeaseQuery {
    #[serde(default)]
    pub force_clear_quarantine: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct IssueViewportTicketRequest {
    /// `view_only`（只读投屏，永不赋予控制权）或 `control`（须持有当前有效独占租约）
    #[serde(default = "default_view_only")]
    pub requested_mode: String,
}

fn default_view_only() -> String {
    "view_only".to_string()
}

#[derive(Debug, Clone, Deserialize)]
pub struct HygieneAckRequest {
    pub lease_id: String,
    pub device_id: String,
    pub binding_generation: i64,
    pub ok: bool,
    #[serde(default)]
    pub detail: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PresignRefreshItem {
    pub execution_id: String,
    pub artifact_uri: String,
    pub content_type: String,
    #[serde(default)]
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PresignRefreshRequest {
    pub expired_items: Vec<PresignRefreshItem>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PresignRefreshedTarget {
    pub artifact_uri: String,
    pub put_url: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PresignRefreshResponseDto {
    pub refreshed_targets: Vec<PresignRefreshedTarget>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceLeaseDto {
    pub lease_id: String,
    pub device_id: String,
    pub edge_agent_id: String,
    pub binding_generation: i64,
    pub lease_epoch: i64,
    pub holder_user_id: String,
    pub holder_display_name: String,
    pub state: String,
    pub acquired_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub released_at: Option<DateTime<Utc>>,
    pub hygiene_confirmed_at: Option<DateTime<Utc>>,
    pub hygiene_detail: Option<String>,
    pub etag: String,
    pub is_held_by_me: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ViewportTicketDto {
    pub ticket: String,
    pub tunnel_ws_url: String,
    pub device_id: String,
    pub binding_generation: i64,
    pub can_control: bool,
    pub lease_id: Option<String>,
    pub lease_epoch: Option<i64>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LeaseWithTicketDto {
    pub lease: DeviceLeaseDto,
    pub viewport: ViewportTicketDto,
}

#[derive(Debug, Clone, Serialize)]
pub struct TestPoolDeviceDto {
    pub id: String,
    pub name: String,
    pub platform: String,
    pub os_version: Option<String>,
    pub tags: Vec<String>,
    pub visibility_scope: String,
    pub allow_schedule: bool,
    pub registry_state: String,
    pub status: String,
    pub binding_generation: i64,
    pub edge_agent_id: String,
    pub agent_hostname: String,
    pub tunnel_online: bool,
    pub can_view_stream: bool,
    pub can_takeover: bool,
    pub active_lease: Option<DeviceLeaseDto>,
}

#[derive(Debug, Clone)]
pub struct LiveControlVerification {
    pub allowed: bool,
    pub reason: Option<String>,
    pub binding_generation: i64,
    pub lease_epoch: Option<i64>,
}

#[derive(Clone)]
pub struct DeviceLeaseService {
    pool: PgPool,
    config: AppConfig,
    authz: AuthzService,
    storage: ObjectStorage,
    events: EventBus,
    clock: Arc<dyn Clock>,
}

impl DeviceLeaseService {
    pub fn new(
        pool: PgPool,
        config: AppConfig,
        authz: AuthzService,
        storage: ObjectStorage,
        events: EventBus,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            pool,
            config,
            authz,
            storage,
            events,
            clock,
        }
    }

    pub fn tunnel_ws_base(&self) -> String {
        std::env::var("TUNNEL_PUBLIC_WS_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("ws://{}", self.config.tunnel_bind_addr))
    }

    /// `GET /api/v1/test/devices`：返回当前用户在项目内可见的受控设备池、实时隧道在线态与当前独占租约状态。
    pub async fn list_test_devices(
        &self,
        actor: &ActorContext,
        project_id: &str,
    ) -> Result<Vec<TestPoolDeviceDto>, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::TestRead)?;
        let has_takeover = authz.has_action(PermissionKey::DeviceTakeover);
        let has_test_run = authz.has_action(PermissionKey::TestRun);
        let now = self.clock.now();

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id;
        let uid = user.user_id.clone();

        #[derive(sqlx::FromRow)]
        struct PoolRow {
            id: String,
            name: String,
            platform: String,
            os_version: Option<String>,
            tags: Value,
            visibility_scope: String,
            allow_schedule: bool,
            registry_state: String,
            status: String,
            binding_generation: i64,
            edge_agent_id: String,
            agent_hostname: String,
            owner_user_id: Option<String>,
            lease_id: Option<String>,
            lease_epoch: Option<i64>,
            lease_binding_gen: Option<i64>,
            lease_holder_id: Option<String>,
            lease_holder_name: Option<String>,
            lease_state: Option<String>,
            lease_acquired_at: Option<DateTime<Utc>>,
            lease_expires_at: Option<DateTime<Utc>>,
            lease_released_at: Option<DateTime<Utc>>,
            lease_hygiene_at: Option<DateTime<Utc>>,
            lease_hygiene_detail: Option<String>,
        }

        let rows: Vec<PoolRow> = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let rows: Vec<PoolRow> = sqlx::query_as(
                    "SELECT d.id, d.name, d.platform, d.os_version, d.tags, d.visibility_scope,
                            d.allow_schedule, d.registry_state, d.status, d.binding_generation,
                            d.edge_agent_id, a.hostname AS agent_hostname, d.owner_user_id,
                            l.id AS lease_id, l.lease_epoch, l.binding_generation AS lease_binding_gen,
                            l.holder_user_id AS lease_holder_id, u.display_name AS lease_holder_name,
                            l.state AS lease_state, l.acquired_at AS lease_acquired_at,
                            l.expires_at AS lease_expires_at, l.released_at AS lease_released_at,
                            l.hygiene_confirmed_at AS lease_hygiene_at, l.hygiene_detail AS lease_hygiene_detail
                     FROM devices d
                     JOIN edge_agents a
                       ON a.tenant_id = d.tenant_id AND a.id = d.edge_agent_id
                     LEFT JOIN device_control_leases l
                       ON l.tenant_id = d.tenant_id AND l.device_id = d.id
                      AND l.state IN ('active', 'releasing', 'quarantined')
                     LEFT JOIN users u
                       ON u.id = l.holder_user_id
                     WHERE d.tenant_id = $1
                       AND d.registry_state = 'registered'
                       AND (
                            d.owner_user_id = $3
                            OR (d.visibility_scope = 'project' AND d.project_id = $2)
                            OR d.visibility_scope = 'tenant'
                       )
                     ORDER BY d.id ASC",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&uid)
                .fetch_all(&mut **tx)
                .await?;
                Ok(rows)
            })
        })
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let tunnel_online = self
                .events
                .is_edge_agent_online(&authz.tenant_id, &r.edge_agent_id)
                .await;
            let is_owner = r.owner_user_id.as_deref() == Some(user.user_id.as_str());
            let can_takeover = has_takeover || (is_owner && has_test_run);
            let active_lease = match (
                r.lease_id,
                r.lease_epoch,
                r.lease_binding_gen,
                r.lease_holder_id,
                r.lease_state,
                r.lease_acquired_at,
                r.lease_expires_at,
            ) {
                (
                    Some(lid),
                    Some(epoch),
                    Some(bgen),
                    Some(holder),
                    Some(mut state),
                    Some(acq),
                    Some(exp),
                ) => {
                    if state == "active" && exp <= now {
                        state = "quarantined".to_string();
                    }
                    let is_mine = holder == user.user_id;
                    Some(DeviceLeaseDto {
                        etag: format_lease_etag(&lid, epoch),
                        lease_id: lid,
                        device_id: r.id.clone(),
                        edge_agent_id: r.edge_agent_id.clone(),
                        binding_generation: bgen,
                        lease_epoch: epoch,
                        holder_user_id: holder,
                        holder_display_name: r
                            .lease_holder_name
                            .unwrap_or_else(|| "已授权成员".to_string()),
                        state,
                        acquired_at: acq,
                        expires_at: exp,
                        released_at: r.lease_released_at,
                        hygiene_confirmed_at: r.lease_hygiene_at,
                        hygiene_detail: r.lease_hygiene_detail,
                        is_held_by_me: is_mine,
                    })
                }
                _ => None,
            };

            let tags: Vec<String> = serde_json::from_value(r.tags).unwrap_or_default();
            out.push(TestPoolDeviceDto {
                id: r.id,
                name: r.name,
                platform: r.platform,
                os_version: r.os_version,
                tags,
                visibility_scope: r.visibility_scope,
                allow_schedule: r.allow_schedule,
                registry_state: r.registry_state,
                status: r.status,
                binding_generation: r.binding_generation,
                edge_agent_id: r.edge_agent_id,
                agent_hostname: r.agent_hostname,
                tunnel_online,
                can_view_stream: true,
                can_takeover,
                active_lease,
            });
        }
        Ok(out)
    }

    /// `POST /api/v1/test/devices/{id}/lease`：申请独占远程控制租约，返回租约详情及短时控制票据。
    pub async fn acquire_lease(
        &self,
        actor: &ActorContext,
        project_id: &str,
        device_id: &str,
        req: AcquireLeaseRequest,
    ) -> Result<LeaseWithTicketDto, AppError> {
        let (lease, viewport, _, _) = self.acquire_lease_for(actor, project_id, device_id, req, None).await?;
        Ok(LeaseWithTicketDto {
            lease,
            viewport: viewport.ok_or_else(|| AppError::Internal(anyhow::anyhow!("missing manual viewport ticket")))?,
        })
    }

    pub(crate) async fn acquire_test_lease(
        &self,
        actor: &ActorContext,
        project_id: &str,
        device_id: &str,
        run_id: &str,
        duration_seconds: i64,
    ) -> Result<(DeviceLeaseDto, String, Option<String>), AppError> {
        let (lease, _, platform, edge_ref) = self.acquire_lease_for(
            actor, project_id, device_id, AcquireLeaseRequest { duration_minutes: 30 }, Some((run_id, duration_seconds)),
        ).await?;
        Ok((lease, platform, edge_ref))
    }

    pub(crate) async fn edge_connected(&self, tenant_id: &str, edge_agent_id: &str) -> bool {
        self.events.is_edge_agent_online(tenant_id, edge_agent_id).await
    }

    async fn acquire_lease_for(
        &self,
        actor: &ActorContext,
        project_id: &str,
        device_id: &str,
        req: AcquireLeaseRequest,
        test_run: Option<(&str, i64)>,
    ) -> Result<(DeviceLeaseDto, Option<ViewportTicketDto>, String, Option<String>), AppError> {
        let test_run_id = test_run.map(|(run_id, _)| run_id.to_owned());
        let test_execution = test_run_id.is_some();
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::TestRead)?;
        if test_execution {
            authz.require_action(PermissionKey::TestRun)?;
        }
        let has_takeover = authz.has_action(PermissionKey::DeviceTakeover);
        let has_test_run = authz.has_action(PermissionKey::TestRun);
        let duration_mins = req.duration_minutes.clamp(1, 60);
        let now = self.clock.now();
        let duration_seconds = test_run.map_or(duration_mins * 60, |(_, seconds)| seconds.clamp(1, 3600));
        let expires_at = now + Duration::seconds(duration_seconds);

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        let uid = user.user_id.clone();
        let uname = user.display_name.clone();
        let did = device_id.to_string();

        let (lease, dev_platform, dev_edge_ref) = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct DevLockRow {
                    edge_agent_id: String,
                    binding_generation: i64,
                    project_id: Option<String>,
                    visibility_scope: String,
                    owner_user_id: Option<String>,
                    registry_state: String,
                    platform: String,
                    edge_ref: Option<String>,
                }
                let dev: Option<DevLockRow> = sqlx::query_as(
                    "SELECT d.edge_agent_id, d.binding_generation, d.project_id, d.visibility_scope,
                            d.owner_user_id, d.registry_state, d.platform,
                            (SELECT o.edge_ref FROM edge_device_observations o
                             WHERE o.tenant_id = d.tenant_id AND o.edge_agent_id = d.edge_agent_id
                               AND o.device_uid = d.device_uid
                             ORDER BY o.seen_at DESC LIMIT 1) AS edge_ref
                     FROM devices d
                     WHERE d.tenant_id = $1 AND d.id = $2
                     FOR UPDATE OF d",
                )
                .bind(&tid)
                .bind(&did)
                .fetch_optional(&mut **tx)
                .await?;
                let Some(dev) = dev else {
                    return Err(AppError::NotFound);
                };

                let is_owner = dev.owner_user_id.as_deref() == Some(uid.as_str());
                let discoverable = is_owner
                    || (dev.visibility_scope == "project"
                        && dev.project_id.as_deref() == Some(pid.as_str()))
                    || dev.visibility_scope == "tenant";
                if !discoverable {
                    return Err(AppError::NotFound);
                }
                if !(has_takeover || (is_owner && has_test_run)) {
                    return Err(AppError::Forbidden(
                        "missing device.takeover permission".to_string(),
                    ));
                }
                if dev.registry_state != "registered" {
                    return Err(AppError::DeviceLockConflict(format!(
                        "device is currently {} and cannot be leased",
                        dev.registry_state
                    )));
                }

                // 校验自动化工作流槽位未占用或隔离
                let wf_busy: (i64,) = sqlx::query_as(
                    "SELECT COUNT(*) FROM workflow_resource_leases
                     WHERE tenant_id = $1 AND resource_key = $2 AND state IN ('held', 'releasing', 'quarantined')",
                )
                .bind(&tid)
                .bind(&did)
                .fetch_one(&mut **tx)
                .await?;
                if wf_busy.0 > 0 {
                    return Err(AppError::DeviceLockConflict(
                        "device is currently held or quarantined by an automated workflow"
                            .to_string(),
                    ));
                }

                // 校验当前独占控制租约
                #[derive(sqlx::FromRow)]
                struct ExistingLeaseRow {
                    id: String,
                    project_id: String,
                    edge_agent_id: String,
                    binding_generation: i64,
                    lease_epoch: i64,
                    holder_user_id: String,
                    purpose: String,
                    state: String,
                    acquired_at: DateTime<Utc>,
                    expires_at: DateTime<Utc>,
                    released_at: Option<DateTime<Utc>>,
                    hygiene_confirmed_at: Option<DateTime<Utc>>,
                    hygiene_detail: Option<String>,
                }
                let existing: Option<ExistingLeaseRow> = sqlx::query_as(
                    "SELECT id, project_id, edge_agent_id, binding_generation, lease_epoch, holder_user_id,
                            purpose, state, acquired_at, expires_at, released_at, hygiene_confirmed_at, hygiene_detail
                     FROM device_control_leases
                     WHERE tenant_id = $1 AND device_id = $2
                       AND state IN ('active', 'releasing', 'quarantined')
                     FOR UPDATE",
                )
                .bind(&tid)
                .bind(&did)
                .fetch_optional(&mut **tx)
                .await?;

                if let Some(ex) = existing {
                    if ex.state == "active" && ex.expires_at <= now {
                        // Keep the exclusive slot closed until edge hygiene is confirmed.
                        return Err(AppError::DeviceLockConflict(
                            "previous lease expired and awaits edge hygiene confirmation"
                                .to_string(),
                        ));
                    }
                    if !test_execution && ex.purpose == "manual_takeover"
                        && ex.state == "active" && ex.holder_user_id == uid && ex.project_id == pid
                    {
                        return Ok((
                            DeviceLeaseDto {
                                etag: format_lease_etag(&ex.id, ex.lease_epoch),
                                lease_id: ex.id,
                                device_id: did,
                                edge_agent_id: ex.edge_agent_id,
                                binding_generation: ex.binding_generation,
                                lease_epoch: ex.lease_epoch,
                                holder_user_id: ex.holder_user_id,
                                holder_display_name: uname,
                                state: ex.state,
                                acquired_at: ex.acquired_at,
                                expires_at: ex.expires_at,
                                released_at: ex.released_at,
                                hygiene_confirmed_at: ex.hygiene_confirmed_at,
                                hygiene_detail: ex.hygiene_detail,
                                is_held_by_me: true,
                            },
                            dev.platform,
                            dev.edge_ref,
                        ));
                    }
                    return Err(AppError::DeviceLockConflict(format!(
                        "device is currently locked (state: {})",
                        ex.state
                    )));
                }

                let max_epoch: (i64,) = sqlx::query_as(
                    "SELECT COALESCE(MAX(lease_epoch), 0)
                     FROM device_control_leases
                     WHERE tenant_id = $1 AND device_id = $2",
                )
                .bind(&tid)
                .bind(&did)
                .fetch_one(&mut **tx)
                .await?;
                let next_epoch = max_epoch.0 + 1;
                let lease_id = format!("dls_{}", ulid::Ulid::generate());

                sqlx::query(
                    "INSERT INTO device_control_leases
                        (id, tenant_id, project_id, device_id, edge_agent_id, binding_generation,
                         lease_epoch, holder_user_id, purpose, state, acquired_at, expires_at, updated_at)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'active', $10, $11, $10)",
                )
                .bind(&lease_id)
                .bind(&tid)
                .bind(&pid)
                .bind(&did)
                .bind(&dev.edge_agent_id)
                .bind(dev.binding_generation)
                .bind(next_epoch)
                .bind(&uid)
                .bind(if test_execution { "test_execution" } else { "manual_takeover" })
                .bind(now)
                .bind(expires_at)
                .execute(&mut **tx)
                .await?;

                if let Some(run_id) = test_run_id {
                    // This transaction already holds the device row lock. Claim and bind
                    // the run with the lease, or roll back both together.
                    let current = AuthzService::authorize_user_in_project_tx(tx, &tid, &pid, &uid).await?;
                    current.require_action(PermissionKey::TestRead)?;
                    current.require_action(PermissionKey::TestRun)?;
                    if !(current.has_action(PermissionKey::DeviceTakeover) || is_owner) {
                        return Err(AppError::Forbidden("missing device.takeover permission".to_owned()));
                    }
                    let claimed = sqlx::query(
                        "UPDATE device_agent_runs r
                         SET status = 'running', edge_agent_id = $6, control_lease_id = $7,
                             control_lease_epoch = $8, execution_deadline_at = $9,
                             started_at = $10, updated_at = $10,
                             evidence_summary = jsonb_set(
                                 jsonb_set(evidence_summary, '{target_device,edge_agent_id}', to_jsonb($6::text)),
                                 '{target_device,lease_id}', to_jsonb($7::text))
                         WHERE r.tenant_id = $1 AND r.project_id = $2 AND r.device_id = $3
                           AND r.owner_user_id = $4 AND r.id = $5 AND r.status = 'queued'
                           AND EXISTS (SELECT 1 FROM users u WHERE u.id = r.owner_user_id AND u.status = 'active')
                           AND (r.agent_id IS NULL OR EXISTS (
                             SELECT 1 FROM agents a WHERE a.tenant_id=r.tenant_id AND a.id=r.agent_id
                               AND a.enabled AND (a.project_id IS NULL OR a.project_id=r.project_id)
                               AND (a.visibility_scope IN ('project','tenant') OR a.is_builtin OR a.created_by=r.owner_user_id)
                           ))
                           AND (r.test_case_id IS NULL OR EXISTS (
                             SELECT 1 FROM test_cases c WHERE c.tenant_id=r.tenant_id AND c.project_id=r.project_id
                               AND c.id=r.test_case_id AND c.platform=$11 AND c.review_status<>'archived'
                               AND (c.visibility_scope='project' OR c.owner_user_id=r.owner_user_id)
                           ))
                           AND NOT EXISTS (
                             SELECT 1 FROM device_agent_runs prev
                             WHERE prev.tenant_id = r.tenant_id AND prev.device_id = r.device_id
                               AND (prev.status = 'running' OR
                                 (prev.status = 'queued' AND (prev.created_at, prev.id) < (r.created_at, r.id)))
                           )",
                    )
                    .bind(&tid).bind(&pid).bind(&did).bind(&uid).bind(&run_id)
                    .bind(&dev.edge_agent_id).bind(&lease_id).bind(next_epoch).bind(expires_at).bind(now).bind(&dev.platform)
                    .execute(&mut **tx).await?.rows_affected();
                    if claimed != 1 {
                        return Err(AppError::DeviceLockConflict("device run is no longer next in the queue".to_owned()));
                    }
                }

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: Some(&pid),
                        actor_id: &uid,
                        actor_type: "user",
                        action: "device.lease.acquired",
                        target_type: "device",
                        target_id: &did,
                        detail: json!({
                            "lease_id": lease_id,
                            "lease_epoch": next_epoch,
                            "binding_generation": dev.binding_generation,
                            "duration_seconds": duration_seconds
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                Ok((
                    DeviceLeaseDto {
                        etag: format_lease_etag(&lease_id, next_epoch),
                        lease_id,
                        device_id: did,
                        edge_agent_id: dev.edge_agent_id,
                        binding_generation: dev.binding_generation,
                        lease_epoch: next_epoch,
                        holder_user_id: uid,
                        holder_display_name: uname,
                        state: "active".to_string(),
                        acquired_at: now,
                        expires_at,
                        released_at: None,
                        hygiene_confirmed_at: None,
                        hygiene_detail: None,
                        is_held_by_me: true,
                    },
                    dev.platform,
                    dev.edge_ref,
                ))
            })
        })
        .await?;

        self.events
            .publish_tunnel_control(TunnelControlEvent {
                tenant_id: authz.tenant_id.clone(),
                kind: "lease_acquired".to_string(),
                agent_id: Some(lease.edge_agent_id.clone()),
                device_id: Some(lease.device_id.clone()),
                lease_id: Some(lease.lease_id.clone()),
                binding_generation: Some(lease.binding_generation),
                lease_epoch: Some(lease.lease_epoch),
                reason: "exclusive control lease acquired".to_string(),
                privacy_policy: None,
                platform: Some(dev_platform.clone()),
                edge_ref: dev_edge_ref.clone(),
            })
            .await;

        if test_execution {
            return Ok((lease, None, dev_platform, dev_edge_ref));
        }
        let ticket_exp = now + Duration::seconds(60);
        let claims = ViewportTicketClaims {
            ticket_id: format!("vpt_{}", ulid::Ulid::generate()),
            tenant_id: authz.tenant_id,
            project_id: authz.project_id,
            user_id: user.user_id.clone(),
            display_name: user.display_name.clone(),
            device_id: lease.device_id.clone(),
            edge_agent_id: lease.edge_agent_id.clone(),
            binding_generation: lease.binding_generation,
            authz_revision: authz.authz_revision,
            can_control: true,
            lease_id: Some(lease.lease_id.clone()),
            lease_epoch: Some(lease.lease_epoch),
            exp: ticket_exp.timestamp(),
            platform: Some(dev_platform.clone()),
            edge_ref: dev_edge_ref.clone(),
        };
        let ticket = sign_viewport_ticket(&claims, &self.config.jwt_secret)?;
        let ws_url = format!(
            "{}/ws/devices/{}/viewport",
            self.tunnel_ws_base().trim_end_matches('/'),
            lease.device_id
        );

        Ok((
            lease.clone(),
            Some(ViewportTicketDto {
                ticket,
                tunnel_ws_url: ws_url,
                device_id: lease.device_id.clone(),
                binding_generation: lease.binding_generation,
                can_control: claims.can_control,
                lease_id: claims.lease_id,
                lease_epoch: claims.lease_epoch,
                expires_at: ticket_exp,
            }),
            dev_platform,
            dev_edge_ref,
        ))
    }

    /// `POST /api/v1/test/devices/{id}/lease/renew`：续租前复核实时权限与版本。
    pub async fn renew_lease(
        &self,
        actor: &ActorContext,
        project_id: &str,
        device_id: &str,
        if_match: &str,
        req: RenewLeaseRequest,
    ) -> Result<DeviceLeaseDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        let has_takeover = authz.has_action(PermissionKey::DeviceTakeover);
        let has_test_run = authz.has_action(PermissionKey::TestRun);
        let extend_mins = req.extend_minutes.clamp(5, 60);
        let now = self.clock.now();
        let next_exp = now + Duration::minutes(extend_mins);

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();
        let uname = user.display_name.clone();
        let did = device_id.to_string();
        let if_match_owned = if_match.to_string();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let owner_row: Option<(Option<String>,)> = sqlx::query_as(
                    "SELECT owner_user_id FROM devices WHERE tenant_id = $1 AND id = $2",
                )
                .bind(&tid)
                .bind(&did)
                .fetch_optional(&mut **tx)
                .await?;
                let Some((dev_owner,)) = owner_row else {
                    return Err(AppError::NotFound);
                };
                let is_owner = dev_owner.as_deref() == Some(uid.as_str());
                if !(has_takeover || (is_owner && has_test_run)) {
                    return Err(AppError::Forbidden(
                        "missing permission to renew device control lease".to_string(),
                    ));
                }

                #[derive(sqlx::FromRow)]
                struct ActiveRow {
                    id: String,
                    edge_agent_id: String,
                    binding_generation: i64,
                    lease_epoch: i64,
                    holder_user_id: String,
                    acquired_at: DateTime<Utc>,
                    expires_at: DateTime<Utc>,
                }
                let row: Option<ActiveRow> = sqlx::query_as(
                    "SELECT id, edge_agent_id, binding_generation, lease_epoch, holder_user_id, acquired_at, expires_at
                     FROM device_control_leases
                     WHERE tenant_id = $1 AND device_id = $2 AND state = 'active'
                       AND project_id = $3 AND purpose = 'manual_takeover'
                     FOR UPDATE",
                )
                .bind(&tid)
                .bind(&did)
                .bind(&pid)
                .fetch_optional(&mut **tx)
                .await?;
                let Some(cur) = row else {
                    return Err(AppError::NotFound);
                };
                if cur.holder_user_id != uid {
                    return Err(AppError::Forbidden(
                        "only the active lease holder can renew".to_string(),
                    ));
                }
                let expected_etag = format_lease_etag(&cur.id, cur.lease_epoch);
                if if_match_owned.trim() != expected_etag {
                    return Err(AppError::PreconditionFailed);
                }
                if cur.expires_at <= now {
                    return Err(AppError::DeviceLockConflict(
                        "lease already expired".to_string(),
                    ));
                }

                sqlx::query(
                    "UPDATE device_control_leases
                     SET expires_at = $3, updated_at = $4
                     WHERE tenant_id = $1 AND id = $2",
                )
                .bind(&tid)
                .bind(&cur.id)
                .bind(next_exp)
                .bind(now)
                .execute(&mut **tx)
                .await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: Some(&pid),
                        actor_id: &uid,
                        actor_type: "user",
                        action: "device.lease.renewed",
                        target_type: "device",
                        target_id: &did,
                        detail: json!({ "lease_id": cur.id, "extend_minutes": extend_mins }),
                        client_ip: None,
                    },
                )
                .await?;

                Ok(DeviceLeaseDto {
                    etag: expected_etag,
                    lease_id: cur.id,
                    device_id: did,
                    edge_agent_id: cur.edge_agent_id,
                    binding_generation: cur.binding_generation,
                    lease_epoch: cur.lease_epoch,
                    holder_user_id: cur.holder_user_id,
                    holder_display_name: uname,
                    state: "active".to_string(),
                    acquired_at: cur.acquired_at,
                    expires_at: next_exp,
                    released_at: None,
                    hygiene_confirmed_at: None,
                    hygiene_detail: None,
                    is_held_by_me: true,
                })
            })
        })
        .await
    }

    /// `DELETE /api/v1/test/devices/{id}/lease`：发起释放，转入 `releasing` 并通过隧道向边缘下发 `ReleaseAndHygiene` 洗消指令。
    pub async fn release_lease(
        &self,
        actor: &ActorContext,
        project_id: &str,
        device_id: &str,
        force_clear_quarantine: bool,
    ) -> Result<DeviceLeaseDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        self.release_lease_for(
            &authz.tenant_id, &authz.project_id, &user.user_id, device_id,
            authz.has_action(PermissionKey::DeviceTakeover), force_clear_quarantine, None,
        ).await
    }

    pub(crate) async fn release_test_lease(
        &self,
        tenant_id: &str,
        project_id: &str,
        owner_id: &str,
        device_id: &str,
        lease_id: &str,
        lease_epoch: i64,
    ) -> Result<DeviceLeaseDto, AppError> {
        // The caller supplies the persisted/claimed run's binding. Cleanup must
        // still run if the original user's project membership has been revoked.
        self.release_lease_for(
            tenant_id, project_id, owner_id, device_id, false, false, Some((lease_id.to_owned(), lease_epoch)),
        ).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn release_lease_for(
        &self,
        tenant_id: &str,
        project_id: &str,
        owner_id: &str,
        device_id: &str,
        has_takeover: bool,
        force_clear_quarantine: bool,
        test_lease: Option<(String, i64)>,
    ) -> Result<DeviceLeaseDto, AppError> {
        let now = self.clock.now();

        let scope = TenantScope::with_project(tenant_id, project_id);
        let tid = tenant_id.to_owned();
        let pid = project_id.to_owned();
        let uid = owner_id.to_owned();
        let did = device_id.to_string();

        let (dto, privacy_policy, dev_platform, dev_edge_ref) =
            run_in_tenant_tx(&self.pool, &scope, move |tx| {
                Box::pin(async move {
                    let dev_row: Option<(Option<String>, Value, String, Option<String>)> =
                        sqlx::query_as(
                            "SELECT d.owner_user_id, d.privacy_policy, d.platform,
                                    (SELECT o.edge_ref FROM edge_device_observations o
                                     WHERE o.tenant_id = d.tenant_id AND o.edge_agent_id = d.edge_agent_id
                                       AND o.device_uid = d.device_uid
                                     ORDER BY o.seen_at DESC LIMIT 1) AS edge_ref
                             FROM devices d
                             WHERE d.tenant_id = $1 AND d.id = $2",
                        )
                        .bind(&tid)
                        .bind(&did)
                        .fetch_optional(&mut **tx)
                        .await?;
                    let Some((dev_owner, privacy_val, dev_platform, dev_edge_ref)) = dev_row else {
                        return Err(AppError::NotFound);
                    };
                let is_owner = dev_owner.as_deref() == Some(uid.as_str());

                #[derive(sqlx::FromRow)]
                struct LeaseRow {
                    id: String,
                    edge_agent_id: String,
                    binding_generation: i64,
                    lease_epoch: i64,
                    holder_user_id: String,
                    holder_name: Option<String>,
                    purpose: String,
                    state: String,
                    acquired_at: DateTime<Utc>,
                    expires_at: DateTime<Utc>,
                }
                let row: Option<LeaseRow> = sqlx::query_as(
                    "SELECT l.id, l.edge_agent_id, l.binding_generation, l.lease_epoch,
                            l.holder_user_id, u.display_name AS holder_name,
                            l.purpose, l.state, l.acquired_at, l.expires_at
                     FROM device_control_leases l
                     LEFT JOIN users u ON u.id = l.holder_user_id
                     WHERE l.tenant_id = $1 AND l.device_id = $2
                       AND l.state IN ('active', 'releasing', 'quarantined')
                       AND l.project_id = $3
                     FOR UPDATE OF l",
                )
                .bind(&tid)
                .bind(&did)
                .bind(&pid)
                .fetch_optional(&mut **tx)
                .await?;
                let Some(cur) = row else {
                    return Err(AppError::NotFound);
                };

                match &test_lease {
                    Some((id, epoch)) if cur.purpose == "test_execution"
                        && cur.id == *id && cur.lease_epoch == *epoch
                        && cur.holder_user_id == uid
                        && cur.state != "releasing" => {}
                    None if cur.purpose == "manual_takeover"
                        || (force_clear_quarantine && cur.state == "quarantined") => {}
                    _ => return Err(AppError::DeviceLockConflict(
                        "当前租约不属于本次操作；不会释放其它运行的租约".into(),
                    )),
                }

                let is_holder = cur.holder_user_id == uid;
                if !(is_holder || is_owner || has_takeover) {
                    return Err(AppError::Forbidden(
                        "not authorized to release this device lease".to_string(),
                    ));
                }

                let (next_state, hygiene_at, hygiene_detail, audit_action) =
                    if force_clear_quarantine && cur.state != "active" {
                        if !(is_owner || has_takeover) {
                            return Err(AppError::Forbidden(
                                "force clearing quarantine requires device owner or takeover admin"
                                    .to_string(),
                            ));
                        }
                        (
                            "released",
                            Some(now),
                            Some("operator_force_cleared".to_string()),
                            "device.lease.force_cleared",
                        )
                    } else {
                        (
                            "releasing",
                            None,
                            Some("awaiting_edge_hygiene_ack".to_string()),
                            "device.lease.releasing",
                        )
                    };

                sqlx::query(
                    "UPDATE device_control_leases
                     SET state = $3, released_at = COALESCE(released_at, $4),
                         hygiene_confirmed_at = $5, hygiene_detail = $6, updated_at = $4
                     WHERE tenant_id = $1 AND id = $2",
                )
                .bind(&tid)
                .bind(&cur.id)
                .bind(next_state)
                .bind(now)
                .bind(hygiene_at)
                .bind(&hygiene_detail)
                .execute(&mut **tx)
                .await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: Some(&pid),
                        actor_id: &uid,
                        actor_type: "user",
                        action: audit_action,
                        target_type: "device",
                        target_id: &did,
                        detail: json!({
                            "lease_id": cur.id,
                            "next_state": next_state
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                let policy: DevicePrivacyHygienePolicy =
                    serde_json::from_value(privacy_val).unwrap_or_default();
                let dto = DeviceLeaseDto {
                    etag: format_lease_etag(&cur.id, cur.lease_epoch),
                    lease_id: cur.id,
                    device_id: did,
                    edge_agent_id: cur.edge_agent_id,
                    binding_generation: cur.binding_generation,
                    lease_epoch: cur.lease_epoch,
                    holder_user_id: cur.holder_user_id.clone(),
                    holder_display_name: cur
                        .holder_name
                        .unwrap_or_else(|| "已授权成员".to_string()),
                    state: next_state.to_string(),
                    acquired_at: cur.acquired_at,
                    expires_at: cur.expires_at,
                    released_at: Some(now),
                    hygiene_confirmed_at: hygiene_at,
                    hygiene_detail,
                    is_held_by_me: cur.holder_user_id == uid,
                };
                Ok((dto, policy, dev_platform, dev_edge_ref))
            })
        })
        .await?;

        self.events
            .publish_tunnel_control(TunnelControlEvent {
                tenant_id: tenant_id.to_owned(),
                kind: "lease_released".to_string(),
                agent_id: Some(dto.edge_agent_id.clone()),
                device_id: Some(dto.device_id.clone()),
                lease_id: Some(dto.lease_id.clone()),
                binding_generation: Some(dto.binding_generation),
                lease_epoch: Some(dto.lease_epoch),
                reason: if dto.state == "released" {
                    "lease force cleared by operator".to_string()
                } else {
                    "lease released; execute edge privacy hygiene".to_string()
                },
                privacy_policy: Some(privacy_policy),
                platform: Some(dev_platform),
                edge_ref: dev_edge_ref,
            })
            .await;

        Ok(dto)
    }

    /// 边缘节点经 HTTP 或 WSS 上报洗消回执后，推进 `releasing/quarantined` -> `released`（失败则转 `quarantined`）。
    pub async fn confirm_hygiene_from_token(
        &self,
        raw_edge_token: &str,
        req: HygieneAckRequest,
    ) -> Result<String, AppError> {
        let token = raw_edge_token.trim();
        if token.is_empty() {
            return Err(AppError::AuthRequired);
        }
        let hash = sha256_hex(token);
        let resolved: Option<(String, String, Option<String>, String)> = sqlx::query_as(
            "SELECT agent_id, tenant_id, project_id, status
             FROM public.edge_resolve_agent_by_token_hash($1)",
        )
        .bind(&hash)
        .fetch_optional(&self.pool)
        .await?;
        let Some((agent_id, tenant_id, _, status)) = resolved else {
            return Err(AppError::AuthTokenExpired);
        };
        if status == "revoked" {
            return Err(AppError::AuthTokenExpired);
        }

        self.confirm_hygiene_by_agent(
            &tenant_id,
            &agent_id,
            &req.lease_id,
            &req.device_id,
            req.binding_generation,
            req.ok,
            &req.detail,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn confirm_hygiene_by_agent(
        &self,
        tenant_id: &str,
        agent_id: &str,
        lease_id: &str,
        device_id: &str,
        binding_generation: i64,
        ok: bool,
        detail: &str,
    ) -> Result<String, AppError> {
        let now = self.clock.now();
        let scope = TenantScope::tenant_only(tenant_id.to_string());
        let tid = tenant_id.to_string();
        let aid = agent_id.to_string();
        let lid = lease_id.to_string();
        let did = device_id.to_string();
        let detail_owned = detail.trim().to_string();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let row: Option<(String, String, i64, String, String)> = sqlx::query_as(
                    "SELECT project_id, edge_agent_id, binding_generation, state, device_id
                     FROM device_control_leases
                     WHERE tenant_id = $1 AND id = $2
                     FOR UPDATE",
                )
                .bind(&tid)
                .bind(&lid)
                .fetch_optional(&mut **tx)
                .await?;
                let Some((pid, lease_agent, lease_bgen, cur_state, lease_dev)) = row else {
                    return Err(AppError::NotFound);
                };
                if lease_agent != aid || lease_dev != did || lease_bgen != binding_generation {
                    return Err(AppError::Conflict(
                        "hygiene receipt does not match lease agent or binding_generation"
                            .to_string(),
                    ));
                }
                if cur_state == "released" {
                    return Ok("released".to_string());
                }
                if !matches!(cur_state.as_str(), "releasing" | "quarantined" | "active") {
                    return Ok(cur_state);
                }

                let next_state = if ok { "released" } else { "quarantined" };
                let confirmed_at = if ok { Some(now) } else { None };
                let final_detail = if detail_owned.is_empty() {
                    if ok {
                        "edge_hygiene_verified".to_string()
                    } else {
                        "edge_hygiene_failed".to_string()
                    }
                } else {
                    detail_owned
                };

                sqlx::query(
                    "UPDATE device_control_leases
                     SET state = $3, released_at = COALESCE(released_at, $4),
                         hygiene_confirmed_at = $5, hygiene_detail = $6, updated_at = $4
                     WHERE tenant_id = $1 AND id = $2",
                )
                .bind(&tid)
                .bind(&lid)
                .bind(next_state)
                .bind(now)
                .bind(confirmed_at)
                .bind(&final_detail)
                .execute(&mut **tx)
                .await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: Some(&pid),
                        actor_id: &aid,
                        actor_type: "edge_agent",
                        action: if ok {
                            "device.lease.hygiene_confirmed"
                        } else {
                            "device.lease.hygiene_failed"
                        },
                        target_type: "device",
                        target_id: &did,
                        detail: json!({
                            "lease_id": lid,
                            "binding_generation": binding_generation,
                            "detail": final_detail
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                Ok(next_state.to_string())
            })
        })
        .await
    }

    /// `POST /api/v1/test/devices/{id}/viewport-ticket`：严格分离投屏观摩（`view_only`）与独占操控（`control`）。
    pub async fn issue_viewport_ticket(
        &self,
        actor: &ActorContext,
        project_id: &str,
        device_id: &str,
        req: IssueViewportTicketRequest,
    ) -> Result<ViewportTicketDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::TestRead)?;
        let want_control = match req.requested_mode.trim() {
            "view_only" => false,
            "control" => true,
            _ => {
                return Err(AppError::BadRequest(
                    "requested_mode must be 'view_only' or 'control'".to_string(),
                ));
            }
        };
        let has_takeover = authz.has_action(PermissionKey::DeviceTakeover);
        let has_test_run = authz.has_action(PermissionKey::TestRun);
        let now = self.clock.now();

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        let uid = user.user_id.clone();
        let did = device_id.to_string();

        let (edge_agent_id, binding_generation, lease_id, lease_epoch, dev_platform, dev_edge_ref) =
            run_in_tenant_tx(&self.pool, &scope, move |tx| {
                Box::pin(async move {
                    #[derive(sqlx::FromRow)]
                    struct DevRow {
                        edge_agent_id: String,
                        binding_generation: i64,
                        project_id: Option<String>,
                        visibility_scope: String,
                        owner_user_id: Option<String>,
                        registry_state: String,
                        platform: String,
                        edge_ref: Option<String>,
                    }
                    let dev: Option<DevRow> = sqlx::query_as(
                        "SELECT d.edge_agent_id, d.binding_generation, d.project_id, d.visibility_scope,
                                d.owner_user_id, d.registry_state, d.platform,
                                (SELECT o.edge_ref FROM edge_device_observations o
                                 WHERE o.tenant_id = d.tenant_id AND o.edge_agent_id = d.edge_agent_id
                                   AND o.device_uid = d.device_uid
                                 ORDER BY o.seen_at DESC LIMIT 1) AS edge_ref
                         FROM devices d
                         WHERE d.tenant_id = $1 AND d.id = $2",
                    )
                    .bind(&tid)
                    .bind(&did)
                    .fetch_optional(&mut **tx)
                    .await?;
                    let Some(dev) = dev else {
                        return Err(AppError::NotFound);
                    };

                    let is_owner = dev.owner_user_id.as_deref() == Some(uid.as_str());
                    let discoverable = is_owner
                        || (dev.visibility_scope == "project"
                            && dev.project_id.as_deref() == Some(pid.as_str()))
                        || dev.visibility_scope == "tenant";
                    if !discoverable || dev.registry_state == "deregistered" {
                        return Err(AppError::NotFound);
                    }

                    if !want_control {
                        return Ok((
                            dev.edge_agent_id,
                            dev.binding_generation,
                            None,
                            None,
                            dev.platform,
                            dev.edge_ref,
                        ));
                    }

                    if !(has_takeover || (is_owner && has_test_run)) {
                        return Err(AppError::Forbidden(
                            "missing permission for device control".to_string(),
                        ));
                    }

                    let active: Option<(String, i64, i64, String, DateTime<Utc>)> = sqlx::query_as(
                        "SELECT id, lease_epoch, binding_generation, holder_user_id, expires_at
                         FROM device_control_leases
                         WHERE tenant_id = $1 AND device_id = $2 AND state = 'active'
                           AND project_id = $3 AND purpose = 'manual_takeover'",
                    )
                    .bind(&tid)
                    .bind(&did)
                    .bind(&pid)
                    .fetch_optional(&mut **tx)
                    .await?;
                    let Some((lid, epoch, bgen, holder, exp)) = active else {
                        return Err(AppError::DeviceLockConflict(
                            "an active exclusive lease is required before opening control mode"
                                .to_string(),
                        ));
                    };
                    if holder != uid || exp <= now || bgen != dev.binding_generation {
                        return Err(AppError::DeviceLockConflict(
                            "device control lease is not held by caller, expired, or stale"
                                .to_string(),
                        ));
                    }
                    Ok((
                        dev.edge_agent_id,
                        dev.binding_generation,
                        Some(lid),
                        Some(epoch),
                        dev.platform,
                        dev.edge_ref,
                    ))
                })
            })
            .await?;

        let ticket_exp = now + Duration::seconds(60);
        let claims = ViewportTicketClaims {
            ticket_id: format!("vpt_{}", ulid::Ulid::generate()),
            tenant_id: authz.tenant_id,
            project_id: authz.project_id,
            user_id: user.user_id.clone(),
            display_name: user.display_name.clone(),
            device_id: device_id.to_string(),
            edge_agent_id,
            binding_generation,
            authz_revision: authz.authz_revision,
            can_control: want_control,
            lease_id: lease_id.clone(),
            lease_epoch,
            exp: ticket_exp.timestamp(),
            platform: Some(dev_platform),
            edge_ref: dev_edge_ref,
        };
        let ticket = sign_viewport_ticket(&claims, &self.config.jwt_secret)?;
        let ws_url = format!(
            "{}/ws/devices/{}/viewport",
            self.tunnel_ws_base().trim_end_matches('/'),
            device_id
        );

        Ok(ViewportTicketDto {
            ticket,
            tunnel_ws_url: ws_url,
            device_id: device_id.to_string(),
            binding_generation,
            can_control: want_control,
            lease_id,
            lease_epoch,
            expires_at: ticket_exp,
        })
    }

    /// 供 `tunnel-gateway` 在转发每条操控指令前实时复核数据库中的权威租约、绑定代与授权版本（严禁仅凭旧票据放行）。
    pub async fn verify_live_viewport_control(
        &self,
        claims: &ViewportTicketClaims,
    ) -> Result<LiveControlVerification, AppError> {
        if !claims.can_control {
            return Ok(LiveControlVerification {
                allowed: false,
                reason: Some("viewport session is view_only; media does not grant control".into()),
                binding_generation: claims.binding_generation,
                lease_epoch: None,
            });
        }
        let Some(ref lease_id) = claims.lease_id else {
            return Ok(LiveControlVerification {
                allowed: false,
                reason: Some("missing active lease_id".into()),
                binding_generation: claims.binding_generation,
                lease_epoch: None,
            });
        };

        let now = self.clock.now();
        let scope = TenantScope::with_project(claims.tenant_id.clone(), claims.project_id.clone());
        let tid = claims.tenant_id.clone();
        let did = claims.device_id.clone();
        let uid = claims.user_id.clone();
        let lid = lease_id.clone();
        let expected_rev = claims.authz_revision;
        let expected_bgen = claims.binding_generation;
        let expected_epoch = claims.lease_epoch.unwrap_or(0);

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let rev: (i64,) =
                    sqlx::query_as("SELECT authz_revision FROM tenants WHERE id = $1")
                        .bind(&tid)
                        .fetch_one(&mut **tx)
                        .await?;
                if rev.0 != expected_rev {
                    return Ok(LiveControlVerification {
                        allowed: false,
                        reason: Some("authorization_revoked".to_string()),
                        binding_generation: expected_bgen,
                        lease_epoch: None,
                    });
                }

                let dev: Option<(i64, String)> = sqlx::query_as(
                    "SELECT binding_generation, registry_state FROM devices WHERE tenant_id = $1 AND id = $2",
                )
                .bind(&tid)
                .bind(&did)
                .fetch_optional(&mut **tx)
                .await?;
                let Some((cur_bgen, reg_state)) = dev else {
                    return Ok(LiveControlVerification {
                        allowed: false,
                        reason: Some("device_not_found".to_string()),
                        binding_generation: expected_bgen,
                        lease_epoch: None,
                    });
                };
                if reg_state != "registered" || cur_bgen != expected_bgen {
                    return Ok(LiveControlVerification {
                        allowed: false,
                        reason: Some("stale_binding_generation_or_disabled".to_string()),
                        binding_generation: cur_bgen,
                        lease_epoch: None,
                    });
                }

                let lease: Option<(String, String, i64, DateTime<Utc>)> = sqlx::query_as(
                    "SELECT state, holder_user_id, lease_epoch, expires_at
                     FROM device_control_leases
                     WHERE tenant_id = $1 AND id = $2 AND device_id = $3 AND purpose = 'manual_takeover'",
                )
                .bind(&tid)
                .bind(&lid)
                .bind(&did)
                .fetch_optional(&mut **tx)
                .await?;
                let Some((state, holder, epoch, exp)) = lease else {
                    return Ok(LiveControlVerification {
                        allowed: false,
                        reason: Some("lease_not_found".to_string()),
                        binding_generation: cur_bgen,
                        lease_epoch: None,
                    });
                };
                if state != "active" || holder != uid || epoch != expected_epoch || exp <= now {
                    return Ok(LiveControlVerification {
                        allowed: false,
                        reason: Some("lease_expired_or_released".to_string()),
                        binding_generation: cur_bgen,
                        lease_epoch: Some(epoch),
                    });
                }

                Ok(LiveControlVerification {
                    allowed: true,
                    reason: None,
                    binding_generation: cur_bgen,
                    lease_epoch: Some(epoch),
                })
            })
        })
        .await
    }

    /// 供 `tunnel-gateway` 在浏览器投屏握手时校验租户授权版本与设备仍可访问。
    pub async fn verify_live_viewport_access(
        &self,
        claims: &ViewportTicketClaims,
    ) -> Result<bool, AppError> {
        let scope = TenantScope::with_project(claims.tenant_id.clone(), claims.project_id.clone());
        let tid = claims.tenant_id.clone();
        let did = claims.device_id.clone();
        let expected_rev = claims.authz_revision;
        let expected_bgen = claims.binding_generation;

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let rev: Option<(i64,)> =
                    sqlx::query_as("SELECT authz_revision FROM tenants WHERE id = $1")
                        .bind(&tid)
                        .fetch_optional(&mut **tx)
                        .await?;
                if rev.map(|(r,)| r) != Some(expected_rev) {
                    return Ok(false);
                }
                let dev: Option<(i64, String)> = sqlx::query_as(
                    "SELECT binding_generation, registry_state FROM devices WHERE tenant_id = $1 AND id = $2",
                )
                .bind(&tid)
                .bind(&did)
                .fetch_optional(&mut **tx)
                .await?;
                Ok(matches!(dev, Some((bgen, state)) if bgen == expected_bgen && state != "deregistered"))
            })
        })
        .await
    }

    /// `POST /api/v1/edge/presign-refresh`：供边缘 `LocalArtifactSpooler` 断网恢复后批量换取受租户前缀约束的短期 S3 PUT URL。
    pub async fn refresh_presigned_uploads(
        &self,
        raw_edge_token: &str,
        req: PresignRefreshRequest,
    ) -> Result<PresignRefreshResponseDto, AppError> {
        let token = raw_edge_token.trim();
        if token.is_empty() {
            return Err(AppError::AuthRequired);
        }
        if req.expired_items.is_empty() || req.expired_items.len() > 64 {
            return Err(AppError::BadRequest(
                "expired_items must contain 1..=64 items".to_string(),
            ));
        }
        let hash = sha256_hex(token);
        let resolved: Option<(String, String, Option<String>, String)> = sqlx::query_as(
            "SELECT agent_id, tenant_id, project_id, status
             FROM public.edge_resolve_agent_by_token_hash($1)",
        )
        .bind(&hash)
        .fetch_optional(&self.pool)
        .await?;
        let Some((_agent_id, tenant_id, _, status)) = resolved else {
            return Err(AppError::AuthTokenExpired);
        };
        if status == "revoked" {
            return Err(AppError::AuthTokenExpired);
        }

        let required_prefix = format!("tenants/{tenant_id}/artifacts/");
        let ttl_secs = 900u64;
        let expires_at = self.clock.now() + Duration::seconds(ttl_secs as i64);
        let mut refreshed = Vec::with_capacity(req.expired_items.len());

        for item in req.expired_items {
            let uri = item.artifact_uri.trim();
            if !uri.starts_with(&required_prefix)
                || uri.contains("..")
                || item.execution_id.trim().is_empty()
            {
                return Err(AppError::Forbidden(
                    "artifact_uri must remain within the edge agent's tenant artifacts prefix"
                        .to_string(),
                ));
            }
            let ct = if item.content_type.trim().is_empty() {
                "application/octet-stream"
            } else {
                item.content_type.trim()
            };
            let put_url = self.storage.presign_put_object(uri, ct, ttl_secs).await?;
            refreshed.push(PresignRefreshedTarget {
                artifact_uri: uri.to_string(),
                put_url,
                expires_at,
            });
        }

        Ok(PresignRefreshResponseDto {
            refreshed_targets: refreshed,
        })
    }
}

fn format_lease_etag(lease_id: &str, epoch: i64) -> String {
    format!("W/\"lease:{lease_id}:{epoch}\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewport_ticket_sign_verify_and_tamper_rejection() {
        let now = Utc::now().timestamp();
        let claims = ViewportTicketClaims {
            ticket_id: "vpt_1".to_string(),
            tenant_id: "ten_1".to_string(),
            project_id: "prj_1".to_string(),
            user_id: "usr_1".to_string(),
            display_name: "Alice".to_string(),
            device_id: "dev_1".to_string(),
            edge_agent_id: "edge_1".to_string(),
            binding_generation: 2,
            authz_revision: 5,
            can_control: false,
            lease_id: None,
            lease_epoch: None,
            exp: now + 60,
            platform: Some("android".to_string()),
            edge_ref: None,
        };
        let signed = sign_viewport_ticket(&claims, "test-secret").expect("sign");
        let verified = verify_viewport_ticket(&signed, "test-secret", now).expect("verify");
        assert_eq!(verified.device_id, "dev_1");
        assert!(!verified.can_control);

        // Wrong secret fails
        assert!(verify_viewport_ticket(&signed, "wrong-secret", now).is_err());
        // Expired fails
        assert!(verify_viewport_ticket(&signed, "test-secret", now + 120).is_err());
    }
}
