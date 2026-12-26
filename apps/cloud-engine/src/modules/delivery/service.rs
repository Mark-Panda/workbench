use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::PgPool;

use crate::error::AppError;
use crate::infra::clock::Clock;
use crate::infra::db::{run_in_tenant_tx, TenantScope};
use crate::modules::audit::{append_audit_log, NewAuditEntry};
use crate::modules::authz::domain::PermissionKey;
use crate::modules::authz::service::AuthzService;
use crate::modules::identity::domain::ActorContext;

#[derive(Debug, Clone, Deserialize)]
pub struct RegisterCandidateRequest {
    pub registration_key: String,
    pub baseline_id: String,
    pub repo_id: String,
    pub pipeline_id: String,
    pub commit_sha: String,
    pub artifact_digest: String,
    pub environment_version: String,
    pub required_case_ids: Vec<String>,
    #[serde(default = "default_policy_version")]
    pub policy_version: String,
}

fn default_policy_version() -> String {
    "v1".to_string()
}

#[derive(Debug, Clone, Serialize)]
pub struct CandidateDetailDto {
    pub candidate_id: String,
    pub registration_key: String,
    pub baseline_id: String,
    pub baseline_status: String,
    pub repo_id: String,
    pub pipeline_id: String,
    pub commit_sha: String,
    pub artifact_digest: String,
    pub environment_version: String,
    pub policy_version: String,
    pub required_case_ids: Vec<String>,
    pub evaluation_seq: i64,
    pub gate_mode: String,
    pub gate_status: String,
    pub blocking_reasons: Vec<String>,
    pub required_passed_count: usize,
    pub required_total_count: usize,
    /// 部署状态与门禁结论严格分离：报告模式永不把门禁通过显示为已部署（11 专册 §2）。
    pub deployment_status: String,
    pub deployed_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct GateEvaluationResultDto {
    pub candidate_id: String,
    pub evaluation_seq: i64,
    pub status: String,
    pub gate_mode: String,
    pub deployment_status: String,
    pub required_passed_count: usize,
    pub required_total_count: usize,
    pub blocking_reasons: Vec<String>,
    pub decided_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PreDeploymentCheckRequest {
    pub deployment_exec_id: String,
    pub environment_version: String,
    pub artifact_digest: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PreDeploymentCheckResultDto {
    pub allowed: bool,
    pub check_id: String,
    pub candidate_id: String,
    pub evaluation_seq: i64,
    pub gate_mode: String,
    /// 复核成功不等于已部署完成，部署事实必须来自独立可信 CI/CD 部署事件。
    pub deployment_status: String,
    pub checked_at: DateTime<Utc>,
}

#[derive(Clone)]
pub struct DeliveryService {
    pool: PgPool,
    authz: AuthzService,
    clock: Arc<dyn Clock>,
}

impl DeliveryService {
    pub fn new(pool: PgPool, authz: AuthzService, clock: Arc<dyn Clock>) -> Self {
        Self { pool, authz, clock }
    }

    /// 登记发布候选（`POST /api/v1/projects/{pid}/release-candidates`）。
    /// - 仅可信 CI 服务身份可登记用于发布门禁的制品（11 专册 §2：手工发起不能跳过 CI 证明）；
    /// - 同一 `registration_key` 幂等返回原候选；不同制品摘要必须登记为新候选。
    pub async fn register_candidate(
        &self,
        actor: &ActorContext,
        project_id: &str,
        req: RegisterCandidateRequest,
    ) -> Result<CandidateDetailDto, AppError> {
        let ci = match actor {
            ActorContext::Ci(c) => c,
            ActorContext::User(_) => {
                return Err(AppError::Forbidden(
                    "only verified CI service identity may register release candidates".to_string(),
                ));
            }
        };

        let authz = self.authz.authorize_project(actor, project_id).await?;
        if !authz.has_action(PermissionKey::DeliveryGateVerify)
            && !authz.has_action(PermissionKey::TestRun)
        {
            return Err(AppError::Forbidden(
                "missing delivery.gate.verify or test.run scope".to_string(),
            ));
        }

        if req.registration_key.trim().is_empty()
            || req.commit_sha.trim().is_empty()
            || req.artifact_digest.trim().is_empty()
            || req.environment_version.trim().is_empty()
            || req.required_case_ids.is_empty()
        {
            return Err(AppError::InvalidRunInput(
                "registration_key, commit_sha, artifact_digest, environment_version, and required_case_ids are required".to_string(),
            ));
        }

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        let ci_id = ci.api_key_id.clone();
        let now = self.clock.now();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                // 幂等检查
                #[derive(sqlx::FromRow)]
                struct ExistingRc {
                    id: String,
                    registration_key: String,
                    baseline_id: String,
                    repo_id: String,
                    pipeline_id: String,
                    commit_sha: String,
                    artifact_digest: String,
                    environment_version: String,
                    policy_version: String,
                    required_case_ids: Value,
                    evaluation_seq: i64,
                    gate_mode: String,
                    deployed_at: Option<DateTime<Utc>>,
                    created_at: DateTime<Utc>,
                }

                let existing: Option<ExistingRc> = sqlx::query_as(
                    "SELECT id, registration_key, baseline_id, repo_id, pipeline_id, commit_sha,
                            artifact_digest, environment_version, policy_version, required_case_ids,
                            evaluation_seq, gate_mode, deployed_at, created_at
                     FROM release_candidates
                     WHERE tenant_id = $1 AND project_id = $2 AND registration_key = $3",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(req.registration_key.trim())
                .fetch_optional(&mut **tx)
                .await?;

                if let Some(rc) = existing {
                    if rc.artifact_digest != req.artifact_digest.trim()
                        || rc.commit_sha != req.commit_sha.trim()
                        || rc.environment_version != req.environment_version.trim()
                    {
                        return Err(AppError::CandidateMismatch(
                            "registration_key already bound to different commit, artifact_digest, or environment_version".to_string(),
                        ));
                    }
                    let bl_status: String = sqlx::query_scalar(
                        "SELECT status FROM requirement_baselines WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&rc.baseline_id)
                    .fetch_one(&mut **tx)
                    .await?;
                    let req_cases: Vec<String> =
                        serde_json::from_value(rc.required_case_ids).unwrap_or_default();
                    let req_total = req_cases.len();
                    return Ok(CandidateDetailDto {
                        candidate_id: rc.id,
                        registration_key: rc.registration_key,
                        baseline_id: rc.baseline_id,
                        baseline_status: bl_status,
                        repo_id: rc.repo_id,
                        pipeline_id: rc.pipeline_id,
                        commit_sha: rc.commit_sha,
                        artifact_digest: rc.artifact_digest,
                        environment_version: rc.environment_version,
                        policy_version: rc.policy_version,
                        required_case_ids: req_cases,
                        evaluation_seq: rc.evaluation_seq,
                        gate_mode: rc.gate_mode,
                        gate_status: "pending".to_string(),
                        blocking_reasons: Vec::new(),
                        required_passed_count: 0,
                        required_total_count: req_total,
                        deployment_status: if rc.deployed_at.is_some() {
                            "deployed".to_string()
                        } else {
                            "not_deployed".to_string()
                        },
                        deployed_at: rc.deployed_at,
                        created_at: rc.created_at,
                    });
                }

                // 校验基线处于 approved 状态
                let bl_status: Option<String> = sqlx::query_scalar(
                    "SELECT status
                     FROM requirement_baselines
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(req.baseline_id.trim())
                .fetch_optional(&mut **tx)
                .await?;

                let Some(bl_status) = bl_status else {
                    return Err(AppError::InvalidRunInput(
                        "baseline_id not found in project".to_string(),
                    ));
                };
                if bl_status != "approved" {
                    return Err(AppError::GateBlocked(format!(
                        "cannot register candidate against baseline in status '{bl_status}'"
                    )));
                }

                // 校验必测用例均已审阅
                let unique_case_ids: Vec<String> = req
                    .required_case_ids
                    .iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();

                let reviewed_cnt: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*)
                     FROM test_cases
                     WHERE tenant_id = $1 AND project_id = $2
                       AND review_status = 'reviewed' AND id = ANY($3)",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&unique_case_ids)
                .fetch_one(&mut **tx)
                .await?;

                if reviewed_cnt as usize != unique_case_ids.len() {
                    return Err(AppError::InvalidRunInput(
                        "all required_case_ids must exist and be in 'reviewed' status".to_string(),
                    ));
                }

                let rc_id = format!("rc_{}", ulid::Ulid::generate());
                let manifest_ref = format!(
                    "manifests/{tid}/{pid}/{rc_id}/{}.json",
                    req.commit_sha.trim()
                );
                let cases_json = json!(unique_case_ids);

                sqlx::query(
                    "INSERT INTO release_candidates
                        (tenant_id, project_id, id, registration_key, baseline_id, manifest_ref,
                         evaluation_seq, repo_id, pipeline_id, commit_sha, artifact_digest,
                         environment_version, policy_version, required_case_ids, gate_mode, created_at)
                     VALUES ($1, $2, $3, $4, $5, $6, 0, $7, $8, $9, $10, $11, $12, $13, 'report_only', $14)",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&rc_id)
                .bind(req.registration_key.trim())
                .bind(req.baseline_id.trim())
                .bind(&manifest_ref)
                .bind(req.repo_id.trim())
                .bind(req.pipeline_id.trim())
                .bind(req.commit_sha.trim())
                .bind(req.artifact_digest.trim())
                .bind(req.environment_version.trim())
                .bind(req.policy_version.trim())
                .bind(&cases_json)
                .bind(now)
                .execute(&mut **tx)
                .await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: Some(&pid),
                        actor_id: &ci_id,
                        actor_type: "ci",
                        action: "delivery.candidate.register",
                        target_type: "release_candidate",
                        target_id: &rc_id,
                        detail: json!({
                            "baseline_id": req.baseline_id.trim(),
                            "commit_sha": req.commit_sha.trim(),
                            "artifact_digest": req.artifact_digest.trim(),
                            "environment_version": req.environment_version.trim(),
                            "required_case_count": unique_case_ids.len()
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                let req_total = unique_case_ids.len();
                Ok(CandidateDetailDto {
                    candidate_id: rc_id,
                    registration_key: req.registration_key.trim().to_string(),
                    baseline_id: req.baseline_id.trim().to_string(),
                    baseline_status: bl_status,
                    repo_id: req.repo_id.trim().to_string(),
                    pipeline_id: req.pipeline_id.trim().to_string(),
                    commit_sha: req.commit_sha.trim().to_string(),
                    artifact_digest: req.artifact_digest.trim().to_string(),
                    environment_version: req.environment_version.trim().to_string(),
                    policy_version: req.policy_version.trim().to_string(),
                    required_case_ids: unique_case_ids,
                    evaluation_seq: 0,
                    gate_mode: "report_only".to_string(),
                    gate_status: "pending".to_string(),
                    blocking_reasons: Vec::new(),
                    required_passed_count: 0,
                    required_total_count: req_total,
                    deployment_status: "not_deployed".to_string(),
                    deployed_at: None,
                    created_at: now,
                })
            })
        })
        .await
    }

    /// 执行确定性发布门禁评估并追加版本化决策记录（AC-08）。
    /// 检查：基线撤回、候选撤销、无证据/必测缺失、首次尝试未通过、实际制品摘要不符、环境指纹不符。
    /// 报告模式永不将通过结果写成已部署。
    pub async fn evaluate_gate(
        &self,
        actor: &ActorContext,
        project_id: &str,
        candidate_id: &str,
    ) -> Result<GateEvaluationResultDto, AppError> {
        let authz = self.authz.authorize_project(actor, project_id).await?;
        if !authz.has_action(PermissionKey::DeliveryRead)
            && !authz.has_action(PermissionKey::DeliveryGateVerify)
        {
            return Err(AppError::Forbidden(
                "missing delivery.read or delivery.gate.verify".to_string(),
            ));
        }

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let cid = candidate_id.to_string();
        let now = self.clock.now();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move { evaluate_gate_in_tx(tx, &tid, &pid, &cid, now).await })
        })
        .await
    }

    /// 列出当前项目下的发布候选列表（按 `delivery.read` 授权，门禁结论与部署状态严格分离）。
    pub async fn list_candidates(
        &self,
        actor: &ActorContext,
        project_id: &str,
    ) -> Result<Vec<CandidateDetailDto>, AppError> {
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::DeliveryRead)?;

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let ids: Vec<(String,)> = sqlx::query_as(
                    "SELECT id
                     FROM release_candidates
                     WHERE tenant_id = $1 AND project_id = $2
                     ORDER BY created_at DESC, id DESC
                     LIMIT 50",
                )
                .bind(&tid)
                .bind(&pid)
                .fetch_all(&mut **tx)
                .await?;

                let mut items = Vec::with_capacity(ids.len());
                for (cid,) in ids {
                    if let Some(detail) = load_candidate_detail_tx(tx, &tid, &pid, &cid).await? {
                        items.push(detail);
                    }
                }
                Ok(items)
            })
        })
        .await
    }

    /// 读取发布候选详情与当前门禁结论（独立展示 `gate_status` 与 `deployment_status`）。
    pub async fn get_candidate(
        &self,
        actor: &ActorContext,
        project_id: &str,
        candidate_id: &str,
    ) -> Result<CandidateDetailDto, AppError> {
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::DeliveryRead)?;

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let cid = candidate_id.to_string();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                load_candidate_detail_tx(tx, &tid, &pid, &cid)
                    .await?
                    .ok_or(AppError::NotFound)
            })
        })
        .await
    }

    /// 部署前在线实时复核（`POST /api/v1/projects/{pid}/release-candidates/{id}/deployment-checks`）。
    /// - 仅可信 CI 身份可调用；
    /// - 实时核对制品摘要与环境版本（不符 -> `409 CANDIDATE_MISMATCH`）；
    /// - 实时重评基线撤回、候选撤销与合格证据（不满足 -> `409 GATE_BLOCKED` 附可解释原因）；
    /// - 幂等重试返回同一复核记录，但每次仍重新检查实时撤回与门禁状态；
    /// - 复核通过绝不将候选标记为 `deployed`。
    pub async fn verify_pre_deployment_check(
        &self,
        actor: &ActorContext,
        project_id: &str,
        candidate_id: &str,
        req: PreDeploymentCheckRequest,
    ) -> Result<PreDeploymentCheckResultDto, AppError> {
        let ci = match actor {
            ActorContext::Ci(c) => c,
            ActorContext::User(_) => {
                return Err(AppError::Forbidden(
                    "only verified CI service identity may call deployment-checks".to_string(),
                ));
            }
        };

        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::DeliveryGateVerify)?;

        if req.deployment_exec_id.trim().is_empty()
            || req.environment_version.trim().is_empty()
            || req.artifact_digest.trim().is_empty()
        {
            return Err(AppError::InvalidRunInput(
                "deployment_exec_id, environment_version, and artifact_digest are required"
                    .to_string(),
            ));
        }

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let cid = candidate_id.to_string();
        let ci_id = ci.api_key_id.clone();
        let now = self.clock.now();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                // 1. 实时重评门禁（禁止复用旧缓存通过结论）
                let eval = evaluate_gate_in_tx(tx, &tid, &pid, &cid, now).await?;

                let rc_meta: (String, String, String, Option<DateTime<Utc>>) = sqlx::query_as(
                    "SELECT artifact_digest, environment_version, gate_mode, deployed_at
                     FROM release_candidates
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&cid)
                .fetch_one(&mut **tx)
                .await?;

                let (expected_digest, expected_env, gate_mode, deployed_at) = rc_meta;

                // 2. 核对 CI 即将部署的实际制品摘要与目标环境（同提交重打包 artifact_b 必须被拦截！）
                if req.artifact_digest.trim() != expected_digest {
                    return Err(AppError::CandidateMismatch(format!(
                        "ARTIFACT_DIGEST_MISMATCH: expected '{expected_digest}', got '{}'",
                        req.artifact_digest.trim()
                    )));
                }
                if req.environment_version.trim() != expected_env {
                    return Err(AppError::CandidateMismatch(format!(
                        "ENVIRONMENT_VERSION_MISMATCH: expected '{expected_env}', got '{}'",
                        req.environment_version.trim()
                    )));
                }

                // 3. 检查门禁实时结果
                if eval.status != "passed" {
                    return Err(AppError::GateBlocked(format!(
                        "release gate blocked: {}",
                        eval.blocking_reasons.join("; ")
                    )));
                }

                // 4. 幂等登记复核记录（不将候选标成已部署）
                let req_ref = serde_json::to_string(&json!({
                    "deployment_exec_id": req.deployment_exec_id.trim(),
                    "environment_version": req.environment_version.trim(),
                    "artifact_digest": req.artifact_digest.trim(),
                }))
                .unwrap_or_else(|_| "{}".to_string());

                let existing_check: Option<(String, i64, DateTime<Utc>)> = sqlx::query_as(
                    "SELECT candidate_id, evaluation_seq, checked_at
                     FROM release_deployment_checks
                     WHERE tenant_id = $1 AND project_id = $2 AND deployment_exec_id = $3",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(req.deployment_exec_id.trim())
                .fetch_optional(&mut **tx)
                .await?;

                let (eval_seq_out, checked_at) = if let Some((ex_cid, ex_seq, ex_at)) = existing_check {
                    if ex_cid != cid {
                        return Err(AppError::CandidateMismatch(
                            "deployment_exec_id already used for another candidate".to_string(),
                        ));
                    }
                    (ex_seq, ex_at)
                } else {
                    sqlx::query(
                        "INSERT INTO release_deployment_checks
                            (tenant_id, project_id, candidate_id, deployment_exec_id, evaluation_seq, request_ref, checked_at)
                         VALUES ($1, $2, $3, $4, $5, $6, $7)",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&cid)
                    .bind(req.deployment_exec_id.trim())
                    .bind(eval.evaluation_seq)
                    .bind(&req_ref)
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;
                    (eval.evaluation_seq, now)
                };

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: Some(&pid),
                        actor_id: &ci_id,
                        actor_type: "ci",
                        action: "delivery.deployment_check.allow",
                        target_type: "release_candidate",
                        target_id: &cid,
                        detail: json!({
                            "deployment_exec_id": req.deployment_exec_id.trim(),
                            "evaluation_seq": eval_seq_out,
                            "gate_mode": gate_mode
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                Ok(PreDeploymentCheckResultDto {
                    allowed: true,
                    check_id: req.deployment_exec_id.trim().to_string(),
                    candidate_id: cid,
                    evaluation_seq: eval_seq_out,
                    gate_mode,
                    deployment_status: if deployed_at.is_some() {
                        "deployed".to_string()
                    } else {
                        "not_deployed".to_string()
                    },
                    checked_at,
                })
            })
        })
        .await
    }
}

async fn load_candidate_detail_tx(
    tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
    tenant_id: &str,
    project_id: &str,
    candidate_id: &str,
) -> Result<Option<CandidateDetailDto>, AppError> {
    #[derive(sqlx::FromRow)]
    struct RcJoined {
        id: String,
        registration_key: String,
        baseline_id: String,
        baseline_status: String,
        repo_id: String,
        pipeline_id: String,
        commit_sha: String,
        artifact_digest: String,
        environment_version: String,
        policy_version: String,
        required_case_ids: Value,
        evaluation_seq: i64,
        gate_mode: String,
        deployed_at: Option<DateTime<Utc>>,
        created_at: DateTime<Utc>,
    }

    let rc: Option<RcJoined> = sqlx::query_as(
        "SELECT rc.id, rc.registration_key, rc.baseline_id, bl.status AS baseline_status,
                rc.repo_id, rc.pipeline_id, rc.commit_sha, rc.artifact_digest,
                rc.environment_version, rc.policy_version, rc.required_case_ids,
                rc.evaluation_seq, rc.gate_mode, rc.deployed_at, rc.created_at
         FROM release_candidates rc
         JOIN requirement_baselines bl
           ON bl.tenant_id = rc.tenant_id
          AND bl.project_id = rc.project_id
          AND bl.id = rc.baseline_id
         WHERE rc.tenant_id = $1 AND rc.project_id = $2 AND rc.id = $3",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(candidate_id)
    .fetch_optional(&mut **tx)
    .await?;

    let Some(rc) = rc else {
        return Ok(None);
    };

    let req_cases: Vec<String> = serde_json::from_value(rc.required_case_ids).unwrap_or_default();
    let eval_row: Option<(String, String)> = sqlx::query_as(
        "SELECT status, evidence_ref
         FROM release_gate_evaluations
         WHERE tenant_id = $1 AND project_id = $2 AND candidate_id = $3
           AND evaluation_seq = $4",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(candidate_id)
    .bind(rc.evaluation_seq)
    .fetch_optional(&mut **tx)
    .await?;

    let (gate_status, blocking_reasons, required_passed_count) =
        if let Some((st, ev_ref)) = eval_row {
            let parsed: Value = serde_json::from_str(&ev_ref).unwrap_or_else(|_| json!({}));
            let reasons: Vec<String> = parsed
                .get("blocking_reasons")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let passed = parsed
                .get("required_passed_count")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;
            (st, reasons, passed)
        } else {
            ("pending".to_string(), Vec::new(), 0)
        };

    let req_total = req_cases.len();
    Ok(Some(CandidateDetailDto {
        candidate_id: rc.id,
        registration_key: rc.registration_key,
        baseline_id: rc.baseline_id,
        baseline_status: rc.baseline_status,
        repo_id: rc.repo_id,
        pipeline_id: rc.pipeline_id,
        commit_sha: rc.commit_sha,
        artifact_digest: rc.artifact_digest,
        environment_version: rc.environment_version,
        policy_version: rc.policy_version,
        required_case_ids: req_cases,
        evaluation_seq: rc.evaluation_seq,
        gate_mode: rc.gate_mode,
        gate_status,
        blocking_reasons,
        required_passed_count,
        required_total_count: req_total,
        deployment_status: if rc.deployed_at.is_some() {
            "deployed".to_string()
        } else {
            "not_deployed".to_string()
        },
        deployed_at: rc.deployed_at,
        created_at: rc.created_at,
    }))
}

/// 事务内执行确定性门禁评估并追加 `release_gate_evaluations` 不可变决策。
async fn evaluate_gate_in_tx(
    tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
    tenant_id: &str,
    project_id: &str,
    candidate_id: &str,
    now: DateTime<Utc>,
) -> Result<GateEvaluationResultDto, AppError> {
    #[derive(sqlx::FromRow)]
    struct CandidateRow {
        id: String,
        baseline_id: String,
        baseline_status: String,
        artifact_digest: String,
        environment_version: String,
        required_case_ids: Value,
        evaluation_seq: i64,
        revoked_at: Option<DateTime<Utc>>,
        gate_mode: String,
        deployed_at: Option<DateTime<Utc>>,
    }

    let rc: Option<CandidateRow> = sqlx::query_as(
        "SELECT rc.id, rc.baseline_id, bl.status AS baseline_status,
                rc.artifact_digest, rc.environment_version, rc.required_case_ids,
                rc.evaluation_seq, rc.revoked_at, rc.gate_mode, rc.deployed_at
         FROM release_candidates rc
         JOIN requirement_baselines bl
           ON bl.tenant_id = rc.tenant_id
          AND bl.project_id = rc.project_id
          AND bl.id = rc.baseline_id
         WHERE rc.tenant_id = $1 AND rc.project_id = $2 AND rc.id = $3
         FOR UPDATE OF rc",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(candidate_id)
    .fetch_optional(&mut **tx)
    .await?;

    let Some(rc) = rc else {
        return Err(AppError::NotFound);
    };

    let required_cases: Vec<String> =
        serde_json::from_value(rc.required_case_ids).unwrap_or_default();
    let mut blocking_reasons = Vec::new();

    if rc.revoked_at.is_some() {
        blocking_reasons.push("CANDIDATE_REVOKED: release candidate has been revoked".to_string());
    }
    if rc.baseline_status != "approved" {
        blocking_reasons.push(format!(
            "BASELINE_WITHDRAWN: baseline '{}' is in status '{}'",
            rc.baseline_id, rc.baseline_status
        ));
    }

    // 仅采集明确绑定到此 candidate_id 且已完成的共享/受控测试运行证据（禁止借用其他候选/旧提交结果！）
    #[derive(sqlx::FromRow)]
    struct AttemptEvidenceRow {
        test_case_id: String,
        item_state: String,
        first_outcome: Option<String>,
        attempt_outcome: String,
        environment_fingerprint: Option<Value>,
        artifact_id: Option<String>,
    }

    let rows: Vec<AttemptEvidenceRow> = sqlx::query_as(
        "SELECT
            fi.test_case_id,
            fi.state AS item_state,
            fi.first_outcome,
            att.outcome AS attempt_outcome,
            att.environment_fingerprint,
            att.artifact_id
         FROM test_runs tr
         JOIN test_run_frozen_items fi
           ON fi.tenant_id = tr.tenant_id
          AND fi.project_id = tr.project_id
          AND fi.test_run_id = tr.id
         JOIN test_run_item_attempts att
           ON att.tenant_id = fi.tenant_id
          AND att.project_id = fi.project_id
          AND att.frozen_item_id = fi.id
          AND att.attempt_no = 1
         WHERE tr.tenant_id = $1
           AND tr.project_id = $2
           AND tr.release_candidate_id = $3
           AND tr.status = 'completed'
         ORDER BY tr.created_at DESC, att.created_at DESC",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(&rc.id)
    .fetch_all(&mut **tx)
    .await?;

    let mut latest_by_case: HashMap<String, AttemptEvidenceRow> = HashMap::new();
    for row in rows {
        latest_by_case
            .entry(row.test_case_id.clone())
            .or_insert(row);
    }

    let mut qualified_passed = 0usize;
    for case_id in &required_cases {
        let Some(ev) = latest_by_case.get(case_id) else {
            blocking_reasons.push(format!(
                "MISSING_REQUIRED_EVIDENCE: no completed candidate-bound run evidence for case '{case_id}'"
            ));
            continue;
        };

        // 核对真实执行器观测到的环境指纹与实际部署制品摘要（不凭 URL 推断安装版本）
        let observed_env = ev
            .environment_fingerprint
            .as_ref()
            .and_then(|v| v.get("env_version_header"))
            .and_then(|v| v.as_str());
        let observed_digest = ev
            .environment_fingerprint
            .as_ref()
            .and_then(|v| v.get("artifact_digest_header"))
            .and_then(|v| v.as_str());

        if observed_digest != Some(rc.artifact_digest.as_str()) {
            blocking_reasons.push(format!(
                "ARTIFACT_DIGEST_MISMATCH: case '{case_id}' observed digest '{:?}', expected '{}'",
                observed_digest, rc.artifact_digest
            ));
            continue;
        }
        if observed_env != Some(rc.environment_version.as_str()) {
            blocking_reasons.push(format!(
                "ENVIRONMENT_FINGERPRINT_MISMATCH: case '{case_id}' observed env '{:?}', expected '{}'",
                observed_env, rc.environment_version
            ));
            continue;
        }
        if ev.artifact_id.is_none() {
            blocking_reasons.push(format!(
                "MISSING_ARTIFACT_EVIDENCE: case '{case_id}' lacks persisted screenshot artifact"
            ));
            continue;
        }
        if ev.first_outcome.as_deref() != Some("passed")
            || ev.attempt_outcome != "passed"
            || ev.item_state != "passed"
        {
            blocking_reasons.push(format!(
                "REQUIRED_CASE_NOT_FIRST_PASS: case '{case_id}' first_outcome={:?}, state={}",
                ev.first_outcome, ev.item_state
            ));
            continue;
        }

        qualified_passed += 1;
    }

    let status = if blocking_reasons.is_empty() && qualified_passed == required_cases.len() {
        "passed".to_string()
    } else {
        "blocked".to_string()
    };

    let next_seq = rc.evaluation_seq + 1;
    let evidence_ref = serde_json::to_string(&json!({
        "required_total_count": required_cases.len(),
        "required_passed_count": qualified_passed,
        "blocking_reasons": blocking_reasons,
        "evaluated_at": now
    }))
    .unwrap_or_else(|_| "{}".to_string());

    sqlx::query(
        "INSERT INTO release_gate_evaluations
            (tenant_id, project_id, candidate_id, evaluation_seq, status, evidence_ref, decided_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(&rc.id)
    .bind(next_seq)
    .bind(&status)
    .bind(&evidence_ref)
    .bind(now)
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        "UPDATE release_candidates
         SET evaluation_seq = $4
         WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(&rc.id)
    .bind(next_seq)
    .execute(&mut **tx)
    .await?;

    Ok(GateEvaluationResultDto {
        candidate_id: rc.id,
        evaluation_seq: next_seq,
        status,
        gate_mode: rc.gate_mode,
        deployment_status: if rc.deployed_at.is_some() {
            "deployed".to_string()
        } else {
            "not_deployed".to_string()
        },
        required_passed_count: qualified_passed,
        required_total_count: required_cases.len(),
        blocking_reasons,
        decided_at: now,
    })
}
