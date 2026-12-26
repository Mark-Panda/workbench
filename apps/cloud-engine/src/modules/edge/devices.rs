use std::collections::HashSet;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use shared_protocol::DevicePrivacyHygienePolicy;
use sqlx::PgPool;

use crate::error::AppError;
use crate::infra::clock::Clock;
use crate::infra::db::{run_in_tenant_tx, TenantScope};
use crate::modules::audit::{append_audit_log, NewAuditEntry};
use crate::modules::authz::service::AuthzService;
use crate::modules::identity::domain::{sha256_hex, ActorContext};

#[derive(Debug, Clone, Deserialize)]
pub struct ObservedDevicePayload {
    pub edge_ref: String,
    pub attach_session_id: String,
    pub platform: String,
    /// `serial` | `udid` (跨节点稳定物理标识) 或 `local_profile` | `adb_tcp` (仅节点内唯一)
    pub identity_kind: String,
    pub identity_value: String,
    pub display_name: String,
    #[serde(default)]
    pub os_version: Option<String>,
    pub readiness: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct InventorySnapshotRequest {
    pub connection_epoch: i64,
    pub inventory_seq: i64,
    pub devices: Vec<ObservedDevicePayload>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RemovedObservationPayload {
    pub edge_ref: String,
    pub attach_session_id: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct InventoryDeltaRequest {
    pub connection_epoch: i64,
    pub inventory_seq: i64,
    #[serde(default)]
    pub upserts: Vec<ObservedDevicePayload>,
    #[serde(default)]
    pub removed: Vec<RemovedObservationPayload>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InventoryAckDto {
    pub connection_epoch: i64,
    pub committed_seq: i64,
    pub resync_required: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceDiscoveryDto {
    pub discovery_id: String,
    pub edge_agent_id: String,
    pub agent_hostname: String,
    pub platform: String,
    pub display_name: String,
    pub suggested_name: String,
    pub masked_identity: String,
    pub attach_session_id: String,
    pub readiness: String,
    pub present: bool,
    pub capabilities: Vec<String>,
    pub seen_at: DateTime<Utc>,
    /// 仅当操作者同时有权管理已注册设备与目标节点时才返回，否则为 null（08 专册 §3）
    pub transfer_candidate_device_id: Option<String>,
    pub transfer_source_agent_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RegisterDeviceRequest {
    #[serde(default)]
    pub discovery_id: Option<String>,
    #[serde(default)]
    pub edge_agent_id: Option<String>,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub connection_ref: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default = "default_owner_only")]
    pub visibility_scope: String,
    #[serde(default)]
    pub privacy_policy: Option<DevicePrivacyHygienePolicy>,
}

fn default_owner_only() -> String {
    "owner_only".to_string()
}

#[derive(Debug, Clone, Deserialize)]
pub struct PatchDeviceRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub visibility_scope: Option<String>,
    #[serde(default)]
    pub allow_schedule: Option<bool>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub privacy_policy: Option<DevicePrivacyHygienePolicy>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TransferDeviceRequest {
    pub discovery_id: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RegisteredDeviceDto {
    pub id: String,
    pub project_id: Option<String>,
    pub edge_agent_id: String,
    pub agent_hostname: String,
    pub agent_status: String,
    pub agent_mode: String,
    pub agent_last_seen_at: Option<DateTime<Utc>>,
    pub effective_online: bool,
    pub owner_display_name: Option<String>,
    pub standard_name: String,
    pub binding_generation: i64,
    pub masked_identity: String,
    pub name: String,
    pub platform: String,
    pub os_version: Option<String>,
    pub tags: Vec<String>,
    pub visibility_scope: String,
    pub privacy_policy: Value,
    pub allow_schedule: bool,
    pub registry_state: String,
    pub status: String,
    pub owner_user_id: Option<String>,
    pub config_version: i64,
    pub etag: String,
    pub last_seen_at: Option<DateTime<Utc>>,
}

/// 统一生成「用户-设备名称-型号-类型」规范唯一展示名称。
///
/// 约定输入 `raw_name` 优先形如 `"设备名称 (型号)"`（例如 `"HUAWEI Mate 70 (CLS-AL00)"`、
/// `"HUAWEI MatePad Pro (MRR-W29)"`、`"马贤飞的MacBook Pro (Mac14,9)"`），
/// 拆解后统一生成清晰可读、一眼可辨识的：
/// - `PilotMaintainer-HUAWEI Mate 70-CLS-AL00-HarmonyOS真机`
/// - `PilotMaintainer-HUAWEI MatePad Pro-MRR-W29-Android真机`
/// - `PilotMaintainer-马贤飞的MacBook Pro-Mac14,9-macOS宿主机`
/// - `PilotMaintainer-本机Chromium浏览器-Playwright-Web浏览器`
pub fn format_standard_device_name(
    owner_name: Option<&str>,
    raw_name: &str,
    platform: &str,
    os_version: Option<&str>,
) -> String {
    let user_part = owner_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.replace(' ', ""))
        .unwrap_or_else(|| "User".to_string());
    let type_label = match platform {
        "android" => "Android真机",
        "ios" => "iOS真机",
        "harmony" => "HarmonyOS真机",
        "desktop_macos" => "macOS宿主机",
        "desktop_windows" => "Windows宿主机",
        "desktop_linux" => "Linux宿主机",
        "web" => "Web浏览器",
        other => other,
    };
    let clean_raw = raw_name
        .trim()
        .trim_start_matches("真机平板 ")
        .trim_start_matches("宿主机PC ")
        .trim_start_matches("宿主机实测 ")
        .trim();
    // 若名称本身已经满足「用户-...-类型」规范，直接返回
    if clean_raw.starts_with(&format!("{user_part}-")) && clean_raw.ends_with(type_label) {
        return clean_raw.to_string();
    }

    // 优先拆分「设备名称 (型号)」
    let (device_name, explicit_model) = if let (Some(open), Some(close)) =
        (clean_raw.rfind('('), clean_raw.rfind(')'))
    {
        if open < close && close + 1 == clean_raw.len() {
            let name_part = clean_raw[..open].trim();
            let inner = clean_raw[open + 1..close].trim();
            (
                if name_part.is_empty() {
                    inner.to_string()
                } else {
                    name_part.to_string()
                },
                if inner.is_empty() || inner.eq_ignore_ascii_case(name_part) {
                    None
                } else {
                    Some(inner.to_string())
                },
            )
        } else {
            (clean_raw.to_string(), None)
        }
    } else {
        (clean_raw.to_string(), None)
    };

    let device_core = if device_name.is_empty() {
        "Device".to_string()
    } else {
        device_name
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };

    let model_part = explicit_model.or_else(|| {
        os_version
            .map(str::trim)
            .filter(|s| !s.is_empty() && !device_core.to_lowercase().contains(&s.to_lowercase()))
            .map(|s| s.to_string())
    });

    match model_part {
        Some(m) if !m.is_empty() => format!("{user_part}-{device_core}-{m}-{type_label}"),
        _ => format!("{user_part}-{device_core}-{type_label}"),
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceListSummaryDto {
    pub total: usize,
    pub ready_schedulable: usize,
    pub offline: usize,
    pub disabled: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceListResponseDto {
    pub items: Vec<RegisteredDeviceDto>,
    pub summary: DeviceListSummaryDto,
}

#[derive(Clone)]
pub struct DeviceInventoryService {
    pool: PgPool,
    authz: AuthzService,
    clock: Arc<dyn Clock>,
}

impl DeviceInventoryService {
    pub fn new(pool: PgPool, authz: AuthzService, clock: Arc<dyn Clock>) -> Self {
        Self { pool, authz, clock }
    }

    async fn authenticate_edge_token(
        &self,
        raw_edge_token: &str,
    ) -> Result<(String, String, Option<String>), AppError> {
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
        let Some((agent_id, tenant_id, project_id, status)) = resolved else {
            return Err(AppError::AuthTokenExpired);
        };
        if status == "revoked" {
            return Err(AppError::AuthTokenExpired);
        }
        Ok((agent_id, tenant_id, project_id))
    }

    /// 08 专册 §2：`InventorySnapshot` 按节点和 `connection_epoch` 原子应用，不删除已注册记录、不改共享策略。
    /// 支持同连接代内因用户点击「检测设备」或本地 USB 热插拔触发的递增 `inventory_seq >= 1` 全量刷新。
    pub async fn ingest_snapshot(
        &self,
        raw_edge_token: &str,
        req: InventorySnapshotRequest,
    ) -> Result<InventoryAckDto, AppError> {
        if req.connection_epoch <= 0 || req.inventory_seq <= 0 {
            return Err(AppError::BadRequest(
                "snapshot requires positive connection_epoch and positive inventory_seq"
                    .to_string(),
            ));
        }
        let (agent_id, tenant_id, _) = self.authenticate_edge_token(raw_edge_token).await?;
        let now = self.clock.now();
        let scope = TenantScope::tenant_only(tenant_id.clone());
        let tid = tenant_id;
        let aid = agent_id;
        let epoch = req.connection_epoch;
        let seq = req.inventory_seq;
        let devices = req.devices;

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let cur: (i64, i64) = sqlx::query_as(
                    "SELECT inventory_epoch, inventory_seq
                     FROM edge_agents
                     WHERE tenant_id = $1 AND id = $2
                     FOR UPDATE",
                )
                .bind(&tid)
                .bind(&aid)
                .fetch_one(&mut **tx)
                .await?;

                if epoch < cur.0 {
                    return Ok(InventoryAckDto {
                        connection_epoch: cur.0,
                        committed_seq: cur.1,
                        resync_required: true,
                        reason: Some("STALE_CONNECTION_EPOCH".to_string()),
                    });
                }
                if epoch == cur.0 && seq < cur.1 {
                    // 忽略严格乱序的旧序号快照
                    return Ok(InventoryAckDto {
                        connection_epoch: cur.0,
                        committed_seq: cur.1,
                        resync_required: false,
                        reason: None,
                    });
                }

                // 标记本节点此前所有观察为不在场，再按本快照原子 upsert
                sqlx::query(
                    "UPDATE edge_device_observations
                     SET present = FALSE
                     WHERE tenant_id = $1 AND edge_agent_id = $2",
                )
                .bind(&tid)
                .bind(&aid)
                .execute(&mut **tx)
                .await?;

                let mut present_uids = HashSet::new();
                for obs in devices {
                    validate_observation(&obs)?;
                    let device_uid = normalize_device_uid(
                        &aid,
                        &obs.platform,
                        &obs.identity_kind,
                        &obs.identity_value,
                    );
                    present_uids.insert(device_uid.clone());
                    let details = json!({
                        "platform": obs.platform,
                        "identity_kind": obs.identity_kind,
                        "display_name": obs.display_name,
                        "os_version": obs.os_version,
                        "capabilities": obs.capabilities,
                        "masked_identity": mask_uid(&device_uid),
                    });

                    sqlx::query(
                        "INSERT INTO edge_device_observations
                            (id, tenant_id, edge_agent_id, device_uid, edge_ref, attach_session_id,
                             connection_epoch, readiness, present, dismissed, details, seen_at)
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, TRUE, FALSE, $9, $10)
                         ON CONFLICT (tenant_id, edge_agent_id, edge_ref, attach_session_id)
                         DO UPDATE SET
                            connection_epoch = EXCLUDED.connection_epoch,
                            readiness = EXCLUDED.readiness,
                            present = TRUE,
                            details = EXCLUDED.details,
                            seen_at = EXCLUDED.seen_at",
                    )
                    .bind(format!("obs_{}", ulid::Ulid::generate()))
                    .bind(&tid)
                    .bind(&aid)
                    .bind(&device_uid)
                    .bind(&obs.edge_ref)
                    .bind(&obs.attach_session_id)
                    .bind(epoch)
                    .bind(&obs.readiness)
                    .bind(&details)
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;

                    // 仅当设备主记录挂载在本节点时更新在线状态与系统版本元数据；绝不修改机主/可见范围/调度策略
                    let dev_status = if obs.readiness == "ready" {
                        "online"
                    } else {
                        "offline"
                    };
                    sqlx::query(
                        "UPDATE devices
                         SET status = $4, last_seen_at = $5, os_version = COALESCE($6, os_version)
                         WHERE tenant_id = $1 AND edge_agent_id = $2 AND device_uid = $3
                           AND registry_state = 'registered'",
                    )
                    .bind(&tid)
                    .bind(&aid)
                    .bind(&device_uid)
                    .bind(dev_status)
                    .bind(now)
                    .bind(obs.os_version.as_deref())
                    .execute(&mut **tx)
                    .await?;
                }

                // 本快照中消失的挂载在本节点的已注册设备标为 offline（绝不删除记录）
                let present_vec: Vec<String> = present_uids.into_iter().collect();
                sqlx::query(
                    "UPDATE devices
                     SET status = 'offline'
                     WHERE tenant_id = $1 AND edge_agent_id = $2
                       AND registry_state = 'registered'
                       AND NOT (device_uid = ANY($3))",
                )
                .bind(&tid)
                .bind(&aid)
                .bind(&present_vec)
                .execute(&mut **tx)
                .await?;

                sqlx::query(
                    "UPDATE edge_agents
                     SET inventory_epoch = $3,
                         inventory_seq = CASE WHEN inventory_epoch = $3 THEN GREATEST(inventory_seq, $5) ELSE $5 END,
                         status = 'online',
                         last_seen_at = $4
                     WHERE tenant_id = $1 AND id = $2",
                )
                .bind(&tid)
                .bind(&aid)
                .bind(epoch)
                .bind(now)
                .bind(seq)
                .execute(&mut **tx)
                .await?;

                Ok(InventoryAckDto {
                    connection_epoch: epoch,
                    committed_seq: seq,
                    resync_required: false,
                    reason: None,
                })
            })
        })
        .await
    }

    /// 08 专册 §2：`InventoryDelta` 严格检查 `connection_epoch` 与单调连续 `inventory_seq`；跳号返回 `resync_required`。
    pub async fn ingest_delta(
        &self,
        raw_edge_token: &str,
        req: InventoryDeltaRequest,
    ) -> Result<InventoryAckDto, AppError> {
        let (agent_id, tenant_id, _) = self.authenticate_edge_token(raw_edge_token).await?;
        let now = self.clock.now();
        let scope = TenantScope::tenant_only(tenant_id.clone());
        let tid = tenant_id;
        let aid = agent_id;
        let epoch = req.connection_epoch;
        let seq = req.inventory_seq;

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let cur: (i64, i64) = sqlx::query_as(
                    "SELECT inventory_epoch, inventory_seq
                     FROM edge_agents
                     WHERE tenant_id = $1 AND id = $2
                     FOR UPDATE",
                )
                .bind(&tid)
                .bind(&aid)
                .fetch_one(&mut **tx)
                .await?;

                if epoch != cur.0 {
                    return Ok(InventoryAckDto {
                        connection_epoch: cur.0,
                        committed_seq: cur.1,
                        resync_required: true,
                        reason: Some("EPOCH_MISMATCH".to_string()),
                    });
                }
                if seq <= cur.1 {
                    return Ok(InventoryAckDto {
                        connection_epoch: cur.0,
                        committed_seq: cur.1,
                        resync_required: false,
                        reason: None,
                    });
                }
                if seq > cur.1 + 1 {
                    return Ok(InventoryAckDto {
                        connection_epoch: cur.0,
                        committed_seq: cur.1,
                        resync_required: true,
                        reason: Some("INVENTORY_SEQ_GAP".to_string()),
                    });
                }

                for rem in req.removed {
                    // 仅移除匹配的 attach_session_id，延迟旧拔线不能误杀新接入会话
                    let removed_uid: Option<(String,)> = sqlx::query_as(
                        "UPDATE edge_device_observations
                         SET present = FALSE
                         WHERE tenant_id = $1 AND edge_agent_id = $2
                           AND edge_ref = $3 AND attach_session_id = $4
                         RETURNING device_uid",
                    )
                    .bind(&tid)
                    .bind(&aid)
                    .bind(&rem.edge_ref)
                    .bind(&rem.attach_session_id)
                    .fetch_optional(&mut **tx)
                    .await?;

                    if let Some((duid,)) = removed_uid {
                        sqlx::query(
                            "UPDATE devices
                             SET status = 'offline'
                             WHERE tenant_id = $1 AND edge_agent_id = $2 AND device_uid = $3
                               AND registry_state = 'registered'",
                        )
                        .bind(&tid)
                        .bind(&aid)
                        .bind(&duid)
                        .execute(&mut **tx)
                        .await?;
                    }
                }

                for obs in req.upserts {
                    validate_observation(&obs)?;
                    let device_uid = normalize_device_uid(
                        &aid,
                        &obs.platform,
                        &obs.identity_kind,
                        &obs.identity_value,
                    );
                    let details = json!({
                        "platform": obs.platform,
                        "identity_kind": obs.identity_kind,
                        "display_name": obs.display_name,
                        "os_version": obs.os_version,
                        "capabilities": obs.capabilities,
                        "masked_identity": mask_uid(&device_uid),
                    });

                    sqlx::query(
                        "INSERT INTO edge_device_observations
                            (id, tenant_id, edge_agent_id, device_uid, edge_ref, attach_session_id,
                             connection_epoch, readiness, present, dismissed, details, seen_at)
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, TRUE, FALSE, $9, $10)
                         ON CONFLICT (tenant_id, edge_agent_id, edge_ref, attach_session_id)
                         DO UPDATE SET
                            connection_epoch = EXCLUDED.connection_epoch,
                            readiness = EXCLUDED.readiness,
                            present = TRUE,
                            details = EXCLUDED.details,
                            seen_at = EXCLUDED.seen_at",
                    )
                    .bind(format!("obs_{}", ulid::Ulid::generate()))
                    .bind(&tid)
                    .bind(&aid)
                    .bind(&device_uid)
                    .bind(&obs.edge_ref)
                    .bind(&obs.attach_session_id)
                    .bind(epoch)
                    .bind(&obs.readiness)
                    .bind(&details)
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;

                    let dev_status = if obs.readiness == "ready" {
                        "online"
                    } else {
                        "offline"
                    };
                    sqlx::query(
                        "UPDATE devices
                         SET status = $4, last_seen_at = $5
                         WHERE tenant_id = $1 AND edge_agent_id = $2 AND device_uid = $3
                           AND registry_state = 'registered'",
                    )
                    .bind(&tid)
                    .bind(&aid)
                    .bind(&device_uid)
                    .bind(dev_status)
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;
                }

                sqlx::query(
                    "UPDATE edge_agents
                     SET inventory_seq = $3, status = 'online', last_seen_at = $4
                     WHERE tenant_id = $1 AND id = $2",
                )
                .bind(&tid)
                .bind(&aid)
                .bind(seq)
                .bind(now)
                .execute(&mut **tx)
                .await?;

                Ok(InventoryAckDto {
                    connection_epoch: epoch,
                    committed_seq: seq,
                    resync_required: false,
                    reason: None,
                })
            })
        })
        .await
    }

    pub async fn list_discoveries(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
    ) -> Result<Vec<DeviceDiscoveryDto>, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let membership = self.authz.authorize_tenant(actor, tenant_id).await?;
        let is_tenant_admin = matches!(membership.tenant_role.as_str(), "owner" | "admin");
        let scope = TenantScope::tenant_only(membership.tenant_id.clone());
        let tid = membership.tenant_id;
        let uid = user.user_id.clone();
        let owner_display_name = user.display_name.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct ObsRow {
                    id: String,
                    edge_agent_id: String,
                    agent_hostname: String,
                    device_uid: String,
                    attach_session_id: String,
                    readiness: String,
                    present: bool,
                    details: Value,
                    seen_at: DateTime<Utc>,
                    existing_device_id: Option<String>,
                    existing_agent_id: Option<String>,
                    existing_owner_id: Option<String>,
                    existing_vis: Option<String>,
                    existing_state: Option<String>,
                }

                let rows: Vec<ObsRow> = sqlx::query_as(
                    "SELECT o.id, o.edge_agent_id, a.hostname AS agent_hostname, o.device_uid,
                            o.attach_session_id, o.readiness, o.present, o.details, o.seen_at,
                            d.id AS existing_device_id, d.edge_agent_id AS existing_agent_id,
                            d.owner_user_id AS existing_owner_id, d.visibility_scope AS existing_vis,
                            d.registry_state AS existing_state
                     FROM edge_device_observations o
                     JOIN edge_agents a
                       ON a.tenant_id = o.tenant_id AND a.id = o.edge_agent_id
                     LEFT JOIN devices d
                       ON d.tenant_id = o.tenant_id AND d.device_uid = o.device_uid
                     WHERE o.tenant_id = $1
                       AND o.present = TRUE
                       AND o.dismissed = FALSE
                       AND a.status = 'online'
                       AND (a.owner_user_id = $2 OR ($3 AND a.visibility_scope = 'tenant'))
                     ORDER BY o.seen_at DESC
                     LIMIT 100",
                )
                .bind(&tid)
                .bind(&uid)
                .bind(is_tenant_admin)
                .fetch_all(&mut **tx)
                .await?;

                let mut out = Vec::new();
                for r in rows {
                    // 同节点已注册设备不再作为待注册候选展示
                    if matches!(
                        r.existing_state.as_deref(),
                        Some("registered") | Some("disabled")
                    ) && r.existing_agent_id.as_deref() == Some(r.edge_agent_id.as_str())
                    {
                        continue;
                    }
                    // 已注销设备同一接入会话不自动重新产生候选（08 专册 §1）
                    let mut transfer_device_id = None;
                    let mut transfer_source_agent = None;
                    if let (Some(ex_id), Some(ex_agent)) =
                        (r.existing_device_id, r.existing_agent_id)
                    {
                        if ex_agent != r.edge_agent_id
                            && matches!(
                                r.existing_state.as_deref(),
                                Some("registered") | Some("disabled")
                            )
                        {
                            let can_manage_existing =
                                r.existing_owner_id.as_deref() == Some(uid.as_str())
                                    || (is_tenant_admin
                                        && r.existing_vis.as_deref() == Some("tenant"));
                            if can_manage_existing {
                                transfer_device_id = Some(ex_id);
                                transfer_source_agent = Some(ex_agent);
                            } else {
                                // 08 专册 §3：无权管理原设备时不展示跨节点归属信息，也不允许重复注册
                                continue;
                            }
                        }
                    }

                    let platform = r
                        .details
                        .get("platform")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown")
                        .to_string();
                    let display_name = r
                        .details
                        .get("display_name")
                        .and_then(Value::as_str)
                        .unwrap_or("发现设备")
                        .to_string();
                    let masked_identity = r
                        .details
                        .get("masked_identity")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or_else(|| mask_uid(&r.device_uid));
                    let capabilities: Vec<String> = r
                        .details
                        .get("capabilities")
                        .and_then(|v| serde_json::from_value(v.clone()).ok())
                        .unwrap_or_default();

                    let os_ver = r
                        .details
                        .get("os_version")
                        .and_then(Value::as_str);
                    let suggested_name = format_standard_device_name(
                        Some(&owner_display_name),
                        &display_name,
                        &platform,
                        os_ver,
                    );

                    out.push(DeviceDiscoveryDto {
                        discovery_id: r.id,
                        edge_agent_id: r.edge_agent_id,
                        agent_hostname: r.agent_hostname,
                        platform,
                        display_name,
                        suggested_name,
                        masked_identity,
                        attach_session_id: r.attach_session_id,
                        readiness: r.readiness,
                        present: r.present,
                        capabilities,
                        seen_at: r.seen_at,
                        transfer_candidate_device_id: transfer_device_id,
                        transfer_source_agent_id: transfer_source_agent,
                    });
                }

                Ok(out)
            })
        })
        .await
    }

    pub async fn dismiss_discovery(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
        discovery_id: &str,
    ) -> Result<(), AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let membership = self.authz.authorize_tenant(actor, tenant_id).await?;
        let is_tenant_admin = matches!(membership.tenant_role.as_str(), "owner" | "admin");
        let scope = TenantScope::tenant_only(membership.tenant_id.clone());
        let tid = membership.tenant_id;
        let uid = user.user_id.clone();
        let did = discovery_id.to_string();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let updated = sqlx::query(
                    "UPDATE edge_device_observations o
                     SET dismissed = TRUE
                     FROM edge_agents a
                     WHERE o.tenant_id = $1 AND o.id = $2
                       AND a.tenant_id = o.tenant_id AND a.id = o.edge_agent_id
                       AND (a.owner_user_id = $3 OR ($4 AND a.visibility_scope = 'tenant'))",
                )
                .bind(&tid)
                .bind(&did)
                .bind(&uid)
                .bind(is_tenant_admin)
                .execute(&mut **tx)
                .await?;
                if updated.rows_affected() == 0 {
                    return Err(AppError::NotFound);
                }
                Ok(())
            })
        })
        .await
    }

    pub async fn list_devices(
        &self,
        actor: &ActorContext,
        project_id: &str,
    ) -> Result<DeviceListResponseDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct Row {
                    id: String,
                    project_id: Option<String>,
                    edge_agent_id: String,
                    agent_hostname: String,
                    agent_status: String,
                    agent_mode: String,
                    agent_last_seen_at: Option<DateTime<Utc>>,
                    owner_display_name: Option<String>,
                    binding_generation: i64,
                    device_uid: String,
                    name: String,
                    platform: String,
                    os_version: Option<String>,
                    tags: Value,
                    visibility_scope: String,
                    privacy_policy: Value,
                    allow_schedule: bool,
                    registry_state: String,
                    status: String,
                    owner_user_id: Option<String>,
                    config_version: i64,
                    last_seen_at: Option<DateTime<Utc>>,
                }

                let rows: Vec<Row> = sqlx::query_as(
                    "SELECT d.id, d.project_id, d.edge_agent_id, a.hostname AS agent_hostname,
                            a.status AS agent_status, a.agent_mode, a.last_seen_at AS agent_last_seen_at,
                            u.display_name AS owner_display_name,
                            d.binding_generation, d.device_uid, d.name, d.platform, d.os_version,
                            d.tags, d.visibility_scope, d.privacy_policy, d.allow_schedule,
                            d.registry_state, d.status, d.owner_user_id, d.config_version, d.last_seen_at
                     FROM devices d
                     JOIN edge_agents a
                       ON a.tenant_id = d.tenant_id AND a.id = d.edge_agent_id
                     LEFT JOIN users u
                       ON u.id = d.owner_user_id
                     WHERE d.tenant_id = $1
                       AND d.registry_state <> 'deregistered'
                       AND (
                            d.owner_user_id = $3
                            OR (d.visibility_scope = 'project' AND d.project_id = $2)
                            OR d.visibility_scope = 'tenant'
                       )
                     ORDER BY (a.status = 'online' AND d.status = 'online') DESC, d.registered_at DESC NULLS LAST, d.id ASC",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&uid)
                .fetch_all(&mut **tx)
                .await?;

                let mut items = Vec::with_capacity(rows.len());
                let mut ready_schedulable = 0;
                let mut offline = 0;
                let mut disabled = 0;

                for r in rows {
                    let effective_online = r.agent_status == "online"
                        && r.registry_state == "registered"
                        && r.status == "online";
                    let effective_status = if effective_online {
                        "ready".to_string()
                    } else if r.registry_state == "disabled" {
                        "disabled".to_string()
                    } else {
                        "offline".to_string()
                    };
                    if r.registry_state == "disabled" {
                        disabled += 1;
                    } else if !effective_online {
                        offline += 1;
                    } else if r.allow_schedule {
                        ready_schedulable += 1;
                    }
                    let tags: Vec<String> = serde_json::from_value(r.tags).unwrap_or_default();
                    let standard_name = format_standard_device_name(
                        r.owner_display_name.as_deref(),
                        &r.name,
                        &r.platform,
                        r.os_version.as_deref(),
                    );
                    items.push(RegisteredDeviceDto {
                        etag: format_device_etag(&r.id, r.config_version),
                        id: r.id,
                        project_id: r.project_id,
                        edge_agent_id: r.edge_agent_id,
                        agent_hostname: r.agent_hostname,
                        agent_status: r.agent_status,
                        agent_mode: r.agent_mode,
                        agent_last_seen_at: r.agent_last_seen_at,
                        effective_online,
                        owner_display_name: r.owner_display_name,
                        standard_name,
                        binding_generation: r.binding_generation,
                        masked_identity: mask_uid(&r.device_uid),
                        name: r.name,
                        platform: r.platform,
                        os_version: r.os_version,
                        tags,
                        visibility_scope: r.visibility_scope,
                        privacy_policy: r.privacy_policy,
                        allow_schedule: r.allow_schedule,
                        registry_state: r.registry_state,
                        status: effective_status,
                        owner_user_id: r.owner_user_id,
                        config_version: r.config_version,
                        last_seen_at: r.last_seen_at,
                    });
                }

                let summary = DeviceListSummaryDto {
                    total: items.len(),
                    ready_schedulable,
                    offline,
                    disabled,
                };
                Ok(DeviceListResponseDto { items, summary })
            })
        })
        .await
    }

    pub async fn register_device(
        &self,
        actor: &ActorContext,
        project_id: &str,
        req: RegisterDeviceRequest,
    ) -> Result<RegisteredDeviceDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        let tenant_authz = self.authz.authorize_tenant(actor, &authz.tenant_id).await?;
        let is_tenant_admin = matches!(tenant_authz.tenant_role.as_str(), "owner" | "admin");

        if !matches!(
            req.visibility_scope.as_str(),
            "owner_only" | "project" | "tenant"
        ) {
            return Err(AppError::BadRequest(
                "visibility_scope must be owner_only, project, or tenant".to_string(),
            ));
        }
        if req.visibility_scope == "tenant" && !is_tenant_admin {
            return Err(AppError::Forbidden(
                "tenant-visible device registration requires tenant admin or owner".to_string(),
            ));
        }

        let now = self.clock.now();
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();
        let owner_display_name = user.display_name.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let (
                    edge_agent_id,
                    agent_hostname,
                    device_uid,
                    platform,
                    os_version,
                    display_name,
                    attach_session_id,
                    source_kind,
                ) = if let Some(ref did) = req.discovery_id {
                    #[derive(sqlx::FromRow)]
                    struct ObsJoin {
                        edge_agent_id: String,
                        agent_hostname: String,
                        device_uid: String,
                        attach_session_id: String,
                        readiness: String,
                        present: bool,
                        details: Value,
                    }
                    let obs: Option<ObsJoin> = sqlx::query_as(
                        "SELECT o.edge_agent_id, a.hostname AS agent_hostname, o.device_uid,
                                o.attach_session_id, o.readiness, o.present, o.details
                         FROM edge_device_observations o
                         JOIN edge_agents a
                           ON a.tenant_id = o.tenant_id AND a.id = o.edge_agent_id
                         WHERE o.tenant_id = $1 AND o.id = $2
                           AND (a.owner_user_id = $3 OR ($4 AND a.visibility_scope = 'tenant'))
                         FOR UPDATE OF o",
                    )
                    .bind(&tid)
                    .bind(did)
                    .bind(&uid)
                    .bind(is_tenant_admin)
                    .fetch_optional(&mut **tx)
                    .await?;
                    let Some(obs) = obs else {
                        return Err(AppError::NotFound);
                    };
                    if !obs.present {
                        return Err(AppError::Conflict(
                            "discovery candidate is stale or device disconnected".to_string(),
                        ));
                    }
                    if obs.readiness != "ready" {
                        return Err(AppError::Conflict(format!(
                            "cannot register device while readiness is '{}' (must be ready)",
                            obs.readiness
                        )));
                    }
                    let plat = obs
                        .details
                        .get("platform")
                        .and_then(Value::as_str)
                        .unwrap_or("web")
                        .to_string();
                    let os_ver = obs
                        .details
                        .get("os_version")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let raw_default_name = obs
                        .details
                        .get("display_name")
                        .and_then(Value::as_str)
                        .unwrap_or("已注册设备")
                        .to_string();
                    let default_name = format_standard_device_name(
                        Some(&owner_display_name),
                        &raw_default_name,
                        &plat,
                        os_ver.as_deref(),
                    );
                    (
                        obs.edge_agent_id,
                        obs.agent_hostname,
                        obs.device_uid,
                        plat,
                        os_ver,
                        req.name
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .unwrap_or(default_name),
                        Some(obs.attach_session_id),
                        "discovery",
                    )
                } else {
                    let aid = req
                        .edge_agent_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            AppError::BadRequest(
                                "either discovery_id or (edge_agent_id, platform, connection_ref) is required"
                                    .to_string(),
                            )
                        })?;
                    let plat = req
                        .platform
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            AppError::BadRequest("platform is required for manual registration".to_string())
                        })?;
                    let conn_ref = req
                        .connection_ref
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            AppError::BadRequest(
                                "connection_ref is required for manual registration".to_string(),
                            )
                        })?;
                    let agent: Option<(String, String)> = sqlx::query_as(
                        "SELECT hostname, status FROM edge_agents
                         WHERE tenant_id = $1 AND id = $2
                           AND (owner_user_id = $3 OR ($4 AND visibility_scope = 'tenant'))",
                    )
                    .bind(&tid)
                    .bind(aid)
                    .bind(&uid)
                    .bind(is_tenant_admin)
                    .fetch_optional(&mut **tx)
                    .await?;
                    let Some((hostname, status)) = agent else {
                        return Err(AppError::NotFound);
                    };
                    if status == "revoked" {
                        return Err(AppError::Conflict("edge agent has been revoked".to_string()));
                    }
                    let duid = normalize_device_uid(aid, plat, "local_profile", conn_ref);
                    let dname = req
                        .name
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(conn_ref)
                        .to_string();
                    (
                        aid.to_string(),
                        hostname,
                        duid,
                        plat.to_string(),
                        None,
                        dname,
                        None,
                        "manual",
                    )
                };

                // 检查同租户唯一性（08 专册 §3：同一物理设备禁止创建第二个可调度记录）
                let existing: Option<(String, String, Option<String>)> = sqlx::query_as(
                    "SELECT id, registry_state, discovery_session_id
                     FROM devices
                     WHERE tenant_id = $1 AND device_uid = $2
                     FOR UPDATE",
                )
                .bind(&tid)
                .bind(&device_uid)
                .fetch_optional(&mut **tx)
                .await?;

                let privacy_json =
                    serde_json::to_value(req.privacy_policy.unwrap_or_default())
                        .unwrap_or_else(|_| json!({}));
                let tags_json = json!(req.tags);

                let dev_id = if let Some((ex_id, ex_state, ex_sess)) = existing {
                    if ex_state != "deregistered" {
                        return Err(AppError::Conflict(
                            "device is already registered in this tenant (use transfer if moving nodes)"
                                .to_string(),
                        ));
                    }
                    // 08 专册 §1：注销后必须重新接入新会话才可再次注册
                    if attach_session_id.is_some() && ex_sess == attach_session_id {
                        return Err(AppError::Conflict(
                            "deregistered device must be re-attached in a new session before re-registering"
                                .to_string(),
                        ));
                    }
                    sqlx::query(
                        "UPDATE devices
                         SET project_id = $3, edge_agent_id = $4, name = $5, tags = $6,
                             visibility_scope = $7, privacy_policy = $8, allow_schedule = TRUE,
                             registry_state = 'registered', registration_source = $9,
                             discovery_session_id = $10, owner_user_id = $11, registered_by = $11,
                             registered_at = $12, deregistered_at = NULL,
                             config_version = config_version + 1, status = 'online', last_seen_at = $12
                         WHERE tenant_id = $1 AND id = $2",
                    )
                    .bind(&tid)
                    .bind(&ex_id)
                    .bind(&pid)
                    .bind(&edge_agent_id)
                    .bind(&display_name)
                    .bind(&tags_json)
                    .bind(&req.visibility_scope)
                    .bind(&privacy_json)
                    .bind(source_kind)
                    .bind(&attach_session_id)
                    .bind(&uid)
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;
                    ex_id
                } else {
                    let new_id = format!("dev_{}", ulid::Ulid::generate());
                    sqlx::query(
                        "INSERT INTO devices
                            (id, tenant_id, project_id, edge_agent_id, binding_generation, device_uid,
                             name, platform, os_version, tags, visibility_scope, privacy_policy,
                             allow_schedule, registry_state, registration_source, discovery_session_id,
                             owner_user_id, registered_by, registered_at, config_version, status, last_seen_at)
                         VALUES ($1, $2, $3, $4, 1, $5, $6, $7, $8, $9, $10, $11, TRUE,
                                 'registered', $12, $13, $14, $14, $15, 1, 'online', $15)",
                    )
                    .bind(&new_id)
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&edge_agent_id)
                    .bind(&device_uid)
                    .bind(&display_name)
                    .bind(&platform)
                    .bind(&os_version)
                    .bind(&tags_json)
                    .bind(&req.visibility_scope)
                    .bind(&privacy_json)
                    .bind(source_kind)
                    .bind(&attach_session_id)
                    .bind(&uid)
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;
                    new_id
                };

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: Some(&pid),
                        actor_id: &uid,
                        actor_type: "user",
                        action: "edge.device.registered",
                        target_type: "device",
                        target_id: &dev_id,
                        detail: json!({
                            "edge_agent_id": edge_agent_id,
                            "platform": platform,
                            "visibility_scope": req.visibility_scope
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                let standard_name = format_standard_device_name(
                    Some(&owner_display_name),
                    &display_name,
                    &platform,
                    os_version.as_deref(),
                );
                Ok(RegisteredDeviceDto {
                    etag: format_device_etag(&dev_id, 1),
                    id: dev_id,
                    project_id: Some(pid),
                    edge_agent_id,
                    agent_hostname,
                    agent_status: "online".to_string(),
                    agent_mode: "desktop_gui".to_string(),
                    agent_last_seen_at: Some(now),
                    effective_online: true,
                    owner_display_name: Some(owner_display_name),
                    standard_name,
                    binding_generation: 1,
                    masked_identity: mask_uid(&device_uid),
                    name: display_name,
                    platform,
                    os_version,
                    tags: req.tags,
                    visibility_scope: req.visibility_scope,
                    privacy_policy: privacy_json,
                    allow_schedule: true,
                    registry_state: "registered".to_string(),
                    status: "ready".to_string(),
                    owner_user_id: Some(uid),
                    config_version: 1,
                    last_seen_at: Some(now),
                })
            })
        })
        .await
    }

    pub async fn patch_device(
        &self,
        actor: &ActorContext,
        project_id: &str,
        device_id: &str,
        if_match: &str,
        req: PatchDeviceRequest,
    ) -> Result<RegisteredDeviceDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        let tenant_authz = self.authz.authorize_tenant(actor, &authz.tenant_id).await?;
        let is_tenant_admin = matches!(tenant_authz.tenant_role.as_str(), "owner" | "admin");
        let expected_ver =
            parse_device_etag(if_match, device_id).ok_or(AppError::PreconditionFailed)?;

        if let Some(ref vis) = req.visibility_scope {
            if !matches!(vis.as_str(), "owner_only" | "project" | "tenant") {
                return Err(AppError::BadRequest("invalid visibility_scope".to_string()));
            }
            if vis == "tenant" && !is_tenant_admin {
                return Err(AppError::Forbidden(
                    "expanding device visibility to tenant requires tenant admin or owner"
                        .to_string(),
                ));
            }
        }

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();
        let did = device_id.to_string();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct Row {
                    project_id: Option<String>,
                    edge_agent_id: String,
                    agent_hostname: String,
                    binding_generation: i64,
                    device_uid: String,
                    name: String,
                    platform: String,
                    os_version: Option<String>,
                    tags: Value,
                    visibility_scope: String,
                    privacy_policy: Value,
                    allow_schedule: bool,
                    registry_state: String,
                    status: String,
                    owner_user_id: Option<String>,
                    config_version: i64,
                    last_seen_at: Option<DateTime<Utc>>,
                }

                let row: Option<Row> = sqlx::query_as(
                    "SELECT d.project_id, d.edge_agent_id, a.hostname AS agent_hostname,
                            d.binding_generation, d.device_uid, d.name, d.platform, d.os_version,
                            d.tags, d.visibility_scope, d.privacy_policy, d.allow_schedule,
                            d.registry_state, d.status, d.owner_user_id, d.config_version, d.last_seen_at
                     FROM devices d
                     JOIN edge_agents a
                       ON a.tenant_id = d.tenant_id AND a.id = d.edge_agent_id
                     WHERE d.tenant_id = $1 AND d.id = $2
                     FOR UPDATE OF d",
                )
                .bind(&tid)
                .bind(&did)
                .fetch_optional(&mut **tx)
                .await?;
                let Some(cur) = row else {
                    return Err(AppError::NotFound);
                };

                let is_owner = cur.owner_user_id.as_deref() == Some(uid.as_str());
                let allowed = is_owner || (is_tenant_admin && cur.visibility_scope == "tenant");
                if !allowed {
                    return Err(AppError::NotFound);
                }
                if cur.config_version != expected_ver {
                    return Err(AppError::PreconditionFailed);
                }

                let next_name = req
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or(cur.name);
                let next_tags = match req.tags {
                    Some(t) => json!(t),
                    None => cur.tags,
                };
                let next_vis = req.visibility_scope.unwrap_or(cur.visibility_scope);
                let next_allow = req.allow_schedule.unwrap_or(cur.allow_schedule);
                let next_privacy = match req.privacy_policy {
                    Some(p) => serde_json::to_value(p).unwrap_or(cur.privacy_policy),
                    None => cur.privacy_policy,
                };
                // 03 专册 §3.3：停用不改变 allow_schedule
                let next_state = match req.enabled {
                    Some(true) => "registered".to_string(),
                    Some(false) => "disabled".to_string(),
                    None => cur.registry_state,
                };
                let next_ver = cur.config_version + 1;

                sqlx::query(
                    "UPDATE devices
                     SET name = $3, tags = $4, visibility_scope = $5, allow_schedule = $6,
                         privacy_policy = $7, registry_state = $8, config_version = $9
                     WHERE tenant_id = $1 AND id = $2",
                )
                .bind(&tid)
                .bind(&did)
                .bind(&next_name)
                .bind(&next_tags)
                .bind(&next_vis)
                .bind(next_allow)
                .bind(&next_privacy)
                .bind(&next_state)
                .bind(next_ver)
                .execute(&mut **tx)
                .await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: Some(&pid),
                        actor_id: &uid,
                        actor_type: "user",
                        action: "edge.device.updated",
                        target_type: "device",
                        target_id: &did,
                        detail: json!({
                            "registry_state": next_state,
                            "allow_schedule": next_allow,
                            "visibility_scope": next_vis,
                            "config_version": next_ver
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                let tags_vec: Vec<String> = serde_json::from_value(next_tags).unwrap_or_default();
                let standard_name = format_standard_device_name(
                    None,
                    &next_name,
                    &cur.platform,
                    cur.os_version.as_deref(),
                );
                let eff_online = next_state == "registered" && cur.status == "online";
                Ok(RegisteredDeviceDto {
                    etag: format_device_etag(&did, next_ver),
                    id: did,
                    project_id: cur.project_id,
                    edge_agent_id: cur.edge_agent_id,
                    agent_hostname: cur.agent_hostname,
                    agent_status: if eff_online { "online".to_string() } else { "offline".to_string() },
                    agent_mode: "desktop_gui".to_string(),
                    agent_last_seen_at: cur.last_seen_at,
                    effective_online: eff_online,
                    owner_display_name: None,
                    standard_name,
                    binding_generation: cur.binding_generation,
                    masked_identity: mask_uid(&cur.device_uid),
                    name: next_name,
                    platform: cur.platform,
                    os_version: cur.os_version,
                    tags: tags_vec,
                    visibility_scope: next_vis,
                    privacy_policy: next_privacy,
                    allow_schedule: next_allow,
                    registry_state: next_state,
                    status: cur.status,
                    owner_user_id: cur.owner_user_id,
                    config_version: next_ver,
                    last_seen_at: cur.last_seen_at,
                })
            })
        })
        .await
    }

    /// 08 专册 §3：换电脑或机柜迁移。
    /// - 校验原节点已物理释放（原观察 `present = FALSE`）且无活动租约；
    /// - 校验目标观察在线且就绪且 `device_uid` 一致；
    /// - 切换 `edge_agent_id` 并递增 `binding_generation`，保留设备 ID、机主、项目与历史。
    pub async fn transfer_device(
        &self,
        actor: &ActorContext,
        project_id: &str,
        device_id: &str,
        if_match: &str,
        req: TransferDeviceRequest,
    ) -> Result<RegisteredDeviceDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        let tenant_authz = self.authz.authorize_tenant(actor, &authz.tenant_id).await?;
        let is_tenant_admin = matches!(tenant_authz.tenant_role.as_str(), "owner" | "admin");
        let expected_ver =
            parse_device_etag(if_match, device_id).ok_or(AppError::PreconditionFailed)?;

        let now = self.clock.now();
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();
        let did = device_id.to_string();
        let target_disc_id = req.discovery_id.trim().to_string();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct DevRow {
                    project_id: Option<String>,
                    edge_agent_id: String,
                    binding_generation: i64,
                    device_uid: String,
                    name: String,
                    platform: String,
                    os_version: Option<String>,
                    tags: Value,
                    visibility_scope: String,
                    privacy_policy: Value,
                    allow_schedule: bool,
                    registry_state: String,
                    owner_user_id: Option<String>,
                    config_version: i64,
                }
                let dev: Option<DevRow> = sqlx::query_as(
                    "SELECT project_id, edge_agent_id, binding_generation, device_uid, name,
                            platform, os_version, tags, visibility_scope, privacy_policy,
                            allow_schedule, registry_state, owner_user_id, config_version
                     FROM devices
                     WHERE tenant_id = $1 AND id = $2
                     FOR UPDATE",
                )
                .bind(&tid)
                .bind(&did)
                .fetch_optional(&mut **tx)
                .await?;
                let Some(cur) = dev else {
                    return Err(AppError::NotFound);
                };

                let is_owner = cur.owner_user_id.as_deref() == Some(uid.as_str());
                if !(is_owner || (is_tenant_admin && cur.visibility_scope == "tenant")) {
                    return Err(AppError::NotFound);
                }
                if cur.config_version != expected_ver {
                    return Err(AppError::PreconditionFailed);
                }

                // 校验目标观察存在、在线、就绪且与本设备稳定 device_uid 匹配
                #[derive(sqlx::FromRow)]
                struct TargetObs {
                    edge_agent_id: String,
                    agent_hostname: String,
                    device_uid: String,
                    readiness: String,
                    present: bool,
                }
                let target: Option<TargetObs> = sqlx::query_as(
                    "SELECT o.edge_agent_id, a.hostname AS agent_hostname, o.device_uid, o.readiness, o.present
                     FROM edge_device_observations o
                     JOIN edge_agents a
                       ON a.tenant_id = o.tenant_id AND a.id = o.edge_agent_id
                     WHERE o.tenant_id = $1 AND o.id = $2
                       AND (a.owner_user_id = $3 OR ($4 AND a.visibility_scope = 'tenant'))",
                )
                .bind(&tid)
                .bind(&target_disc_id)
                .bind(&uid)
                .bind(is_tenant_admin)
                .fetch_optional(&mut **tx)
                .await?;
                let Some(t) = target else {
                    return Err(AppError::NotFound);
                };
                if t.device_uid != cur.device_uid || !t.present || t.readiness != "ready" {
                    return Err(AppError::Conflict(
                        "target discovery does not match device identity or is not ready"
                            .to_string(),
                    ));
                }
                if t.edge_agent_id == cur.edge_agent_id {
                    return Err(AppError::Conflict(
                        "device is already attached to target edge agent".to_string(),
                    ));
                }

                // 08 专册 §3：原节点必须已物理拔出/释放（present = FALSE）且无活动租约
                let old_still_present: (i64,) = sqlx::query_as(
                    "SELECT COUNT(*) FROM edge_device_observations
                     WHERE tenant_id = $1 AND edge_agent_id = $2
                       AND device_uid = $3 AND present = TRUE",
                )
                .bind(&tid)
                .bind(&cur.edge_agent_id)
                .bind(&cur.device_uid)
                .fetch_one(&mut **tx)
                .await?;
                if old_still_present.0 > 0 {
                    return Err(AppError::Conflict(
                        "DEVICE_TRANSFER_BLOCKED: source edge agent has not released this device yet"
                            .to_string(),
                    ));
                }

                let active_wf_leases: (i64,) = sqlx::query_as(
                    "SELECT COUNT(*) FROM workflow_resource_leases
                     WHERE tenant_id = $1 AND resource_key = $2 AND state IN ('held', 'releasing', 'quarantined')",
                )
                .bind(&tid)
                .bind(&did)
                .fetch_one(&mut **tx)
                .await?;
                let active_ctrl_leases: (i64,) = sqlx::query_as(
                    "SELECT COUNT(*) FROM device_control_leases
                     WHERE tenant_id = $1 AND device_id = $2 AND state IN ('active', 'releasing', 'quarantined')",
                )
                .bind(&tid)
                .bind(&did)
                .fetch_one(&mut **tx)
                .await?;
                if active_wf_leases.0 > 0 || active_ctrl_leases.0 > 0 {
                    return Err(AppError::DeviceTransferBlocked(
                        "device has an active, releasing, or quarantined lease".to_string(),
                    ));
                }

                let next_gen = cur.binding_generation + 1;
                let next_ver = cur.config_version + 1;
                sqlx::query(
                    "UPDATE devices
                     SET edge_agent_id = $3, binding_generation = $4,
                         config_version = $5, status = 'online', last_seen_at = $6
                     WHERE tenant_id = $1 AND id = $2",
                )
                .bind(&tid)
                .bind(&did)
                .bind(&t.edge_agent_id)
                .bind(next_gen)
                .bind(next_ver)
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
                        action: "edge.device.transferred",
                        target_type: "device",
                        target_id: &did,
                        detail: json!({
                            "from_agent_id": cur.edge_agent_id,
                            "to_agent_id": t.edge_agent_id,
                            "binding_generation": next_gen
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                let tags_vec: Vec<String> = serde_json::from_value(cur.tags).unwrap_or_default();
                let standard_name = format_standard_device_name(
                    None,
                    &cur.name,
                    &cur.platform,
                    cur.os_version.as_deref(),
                );
                Ok(RegisteredDeviceDto {
                    etag: format_device_etag(&did, next_ver),
                    id: did,
                    project_id: cur.project_id,
                    edge_agent_id: t.edge_agent_id,
                    agent_hostname: t.agent_hostname,
                    agent_status: "online".to_string(),
                    agent_mode: "desktop_gui".to_string(),
                    agent_last_seen_at: Some(now),
                    effective_online: true,
                    owner_display_name: None,
                    standard_name,
                    binding_generation: next_gen,
                    masked_identity: mask_uid(&cur.device_uid),
                    name: cur.name,
                    platform: cur.platform,
                    os_version: cur.os_version,
                    tags: tags_vec,
                    visibility_scope: cur.visibility_scope,
                    privacy_policy: cur.privacy_policy,
                    allow_schedule: cur.allow_schedule,
                    registry_state: cur.registry_state,
                    status: "ready".to_string(),
                    owner_user_id: cur.owner_user_id,
                    config_version: next_ver,
                    last_seen_at: Some(now),
                })
            })
        })
        .await
    }

    pub async fn deregister_device(
        &self,
        actor: &ActorContext,
        project_id: &str,
        device_id: &str,
    ) -> Result<(), AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        let tenant_authz = self.authz.authorize_tenant(actor, &authz.tenant_id).await?;
        let is_tenant_admin = matches!(tenant_authz.tenant_role.as_str(), "owner" | "admin");
        let now = self.clock.now();
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();
        let did = device_id.to_string();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let row: Option<(Option<String>, String, String)> = sqlx::query_as(
                    "SELECT owner_user_id, visibility_scope, registry_state
                     FROM devices
                     WHERE tenant_id = $1 AND id = $2
                     FOR UPDATE",
                )
                .bind(&tid)
                .bind(&did)
                .fetch_optional(&mut **tx)
                .await?;
                let Some((owner, vis, state)) = row else {
                    return Err(AppError::NotFound);
                };
                if !(owner.as_deref() == Some(uid.as_str())
                    || (is_tenant_admin && vis == "tenant"))
                {
                    return Err(AppError::NotFound);
                }
                if state == "deregistered" {
                    return Ok(());
                }

                let active_wf_leases: (i64,) = sqlx::query_as(
                    "SELECT COUNT(*) FROM workflow_resource_leases
                     WHERE tenant_id = $1 AND resource_key = $2 AND state IN ('held', 'releasing', 'quarantined')",
                )
                .bind(&tid)
                .bind(&did)
                .fetch_one(&mut **tx)
                .await?;
                let active_ctrl_leases: (i64,) = sqlx::query_as(
                    "SELECT COUNT(*) FROM device_control_leases
                     WHERE tenant_id = $1 AND device_id = $2 AND state IN ('active', 'releasing', 'quarantined')",
                )
                .bind(&tid)
                .bind(&did)
                .fetch_one(&mut **tx)
                .await?;
                if active_wf_leases.0 > 0 || active_ctrl_leases.0 > 0 {
                    return Err(AppError::DeviceLockConflict(
                        "cannot deregister device with active, releasing, or quarantined lease"
                            .to_string(),
                    ));
                }

                sqlx::query(
                    "UPDATE devices
                     SET registry_state = 'deregistered', allow_schedule = FALSE,
                         deregistered_at = $3, config_version = config_version + 1
                     WHERE tenant_id = $1 AND id = $2",
                )
                .bind(&tid)
                .bind(&did)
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
                        action: "edge.device.deregistered",
                        target_type: "device",
                        target_id: &did,
                        detail: json!({ "visibility_scope": vis }),
                        client_ip: None,
                    },
                )
                .await?;
                Ok(())
            })
        })
        .await
    }
}

fn validate_observation(obs: &ObservedDevicePayload) -> Result<(), AppError> {
    if obs.edge_ref.trim().is_empty()
        || obs.attach_session_id.trim().is_empty()
        || obs.identity_value.trim().is_empty()
    {
        return Err(AppError::BadRequest(
            "observation requires edge_ref, attach_session_id, and identity_value".to_string(),
        ));
    }
    if !matches!(
        obs.readiness.as_str(),
        "ready" | "needs_authorization" | "unavailable"
    ) {
        return Err(AppError::BadRequest(
            "invalid observation readiness".to_string(),
        ));
    }
    Ok(())
}

/// 08 专册 §1：稳定物理标识跨节点归一化；不可靠/仅本机标识限定在 agent_id 内唯一。
fn normalize_device_uid(
    agent_id: &str,
    platform: &str,
    identity_kind: &str,
    identity_value: &str,
) -> String {
    let plat = platform.trim().to_ascii_lowercase();
    let val = identity_value.trim();
    match identity_kind {
        "serial" | "udid" => sha256_hex(&format!("stable:{plat}:{val}")),
        _ => sha256_hex(&format!("local:{agent_id}:{plat}:{val}")),
    }
}

fn mask_uid(uid: &str) -> String {
    if uid.len() <= 10 {
        format!("dev_{uid}")
    } else {
        format!("dev_{}", &uid[..10])
    }
}

fn format_device_etag(id: &str, version: i64) -> String {
    format!("W/\"device:{id}:{version}\"")
}

fn parse_device_etag(raw: &str, expected_id: &str) -> Option<i64> {
    let inner = raw
        .trim()
        .strip_prefix("W/")
        .unwrap_or(raw.trim())
        .trim_matches('"');
    let mut parts = inner.split(':');
    let prefix = parts.next()?;
    let id = parts.next()?;
    let ver = parts.next()?.parse::<i64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    if prefix == "device" && id == expected_id {
        Some(ver)
    } else {
        None
    }
}
