use std::collections::HashSet;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use shared_protocol::{RunCountsDto, RunStatus, RunSummaryDto, VisibilityScope};

use crate::error::AppError;
use crate::infra::storage::ByteRange;
use crate::modules::authz::domain::EffectiveProjectAuthz;
use crate::modules::identity::domain::ActorContext;

pub const P0_DEFAULT_MAX_DURATION_SECONDS: i64 = 7200; // 2 hours
pub const P0_MIN_DURATION_SECONDS: i64 = 60; // 1 minute
pub const P0_MAX_DURATION_SECONDS: i64 = 28_800; // 8 hours
pub const P0_INITIAL_QUEUE_WAIT_SECONDS: i64 = 1800; // 30 minutes
pub const P0_CLEANUP_WINDOW_SECONDS: i64 = 300; // 5 minutes
pub const IDEMPOTENCY_RETENTION_AFTER_DEADLINE_HOURS: i64 = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    CancelRequested,
    DeadlineExceeded,
    QueueTimeout,
    DeviceWaitTimeout,
    BudgetExhausted,
    AuthorizationRevoked,
    ExecutionFailed,
}

impl StopReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CancelRequested => "cancel_requested",
            Self::DeadlineExceeded => "deadline_exceeded",
            Self::QueueTimeout => "queue_timeout",
            Self::DeviceWaitTimeout => "device_wait_timeout",
            Self::BudgetExhausted => "budget_exhausted",
            Self::AuthorizationRevoked => "authorization_revoked",
            Self::ExecutionFailed => "execution_failed",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "cancel_requested" => Some(Self::CancelRequested),
            "deadline_exceeded" => Some(Self::DeadlineExceeded),
            "queue_timeout" => Some(Self::QueueTimeout),
            "device_wait_timeout" => Some(Self::DeviceWaitTimeout),
            "budget_exhausted" => Some(Self::BudgetExhausted),
            "authorization_revoked" => Some(Self::AuthorizationRevoked),
            "execution_failed" => Some(Self::ExecutionFailed),
            _ => None,
        }
    }

    /// 映射停止原因到合法的最终终态（严格对齐 0002 `durable_workflows_p0_policy_check`）。
    pub const fn terminal_status(self) -> RunStatus {
        match self {
            Self::CancelRequested => RunStatus::Cancelled,
            Self::DeadlineExceeded | Self::QueueTimeout | Self::DeviceWaitTimeout => {
                RunStatus::TimedOut
            }
            Self::BudgetExhausted | Self::AuthorizationRevoked | Self::ExecutionFailed => {
                RunStatus::Failed
            }
        }
    }
}

/// OpenAPI `CreateRun` 请求 DTO（`deny_unknown_fields` 对应 `additionalProperties: false`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateRunRequest {
    pub name: String,
    #[serde(default)]
    pub suite_id: Option<String>,
    #[serde(default)]
    pub case_ids: Option<Vec<String>>,
    #[serde(default)]
    pub release_candidate_id: Option<String>,
    #[serde(default)]
    pub environment_version: Option<String>,
    #[serde(default = "default_max_duration_seconds")]
    pub max_duration_seconds: i64,
}

fn default_max_duration_seconds() -> i64 {
    P0_DEFAULT_MAX_DURATION_SECONDS
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateRunSelection {
    ReleaseCandidate {
        release_candidate_id: String,
    },
    Suite {
        suite_id: String,
        environment_version: String,
    },
    Cases {
        case_ids: Vec<String>,
        environment_version: String,
    },
}

#[derive(Debug, Clone)]
pub struct ValidatedCreateRun {
    pub name: String,
    pub selection: CreateRunSelection,
    pub max_duration_seconds: i64,
}

/// 严格校验 `p0-test-runs.openapi.yaml` 中的 `CreateRun` 互斥规则与边界。
pub fn validate_create_run(req: &CreateRunRequest) -> Result<ValidatedCreateRun, AppError> {
    let name = req.name.trim();
    if name.is_empty() || name.len() > 200 {
        return Err(AppError::InvalidRunInput(
            "name must be between 1 and 200 characters".to_string(),
        ));
    }

    if !(P0_MIN_DURATION_SECONDS..=P0_MAX_DURATION_SECONDS).contains(&req.max_duration_seconds) {
        return Err(AppError::InvalidRunInput(format!(
            "max_duration_seconds must be within {}..={}",
            P0_MIN_DURATION_SECONDS, P0_MAX_DURATION_SECONDS
        )));
    }

    let has_rc = req.release_candidate_id.is_some();
    let has_suite = req.suite_id.is_some();
    let has_cases = req.case_ids.is_some();
    let has_env = req.environment_version.is_some();

    let selection = match (has_rc, has_suite, has_cases) {
        (true, false, false) => {
            if has_env {
                return Err(AppError::InvalidRunInput(
                    "release_candidate_id cannot be combined with environment_version".to_string(),
                ));
            }
            let rc_id = req
                .release_candidate_id
                .as_deref()
                .unwrap_or("")
                .trim()
                .to_string();
            if rc_id.is_empty() {
                return Err(AppError::InvalidRunInput(
                    "release_candidate_id must not be empty".to_string(),
                ));
            }
            CreateRunSelection::ReleaseCandidate {
                release_candidate_id: rc_id,
            }
        }
        (false, true, false) => {
            let env = req
                .environment_version
                .as_deref()
                .unwrap_or("")
                .trim()
                .to_string();
            let suite_id = req.suite_id.as_deref().unwrap_or("").trim().to_string();
            if suite_id.is_empty() || env.is_empty() {
                return Err(AppError::InvalidRunInput(
                    "suite_id and environment_version are required together".to_string(),
                ));
            }
            CreateRunSelection::Suite {
                suite_id,
                environment_version: env,
            }
        }
        (false, false, true) => {
            let env = req
                .environment_version
                .as_deref()
                .unwrap_or("")
                .trim()
                .to_string();
            if env.is_empty() {
                return Err(AppError::InvalidRunInput(
                    "environment_version is required with case_ids".to_string(),
                ));
            }
            let raw_ids = req.case_ids.as_ref().unwrap();
            if raw_ids.is_empty() {
                return Err(AppError::InvalidRunInput(
                    "case_ids must contain at least one case id".to_string(),
                ));
            }
            let mut seen = HashSet::new();
            let mut cleaned = Vec::with_capacity(raw_ids.len());
            for id in raw_ids {
                let t = id.trim();
                if t.is_empty() || !seen.insert(t.to_string()) {
                    return Err(AppError::InvalidRunInput(
                        "case_ids must be non-empty and unique".to_string(),
                    ));
                }
                cleaned.push(t.to_string());
            }
            CreateRunSelection::Cases {
                case_ids: cleaned,
                environment_version: env,
            }
        }
        _ => {
            return Err(AppError::InvalidRunInput(
                "specify exactly one of release_candidate_id, (suite_id + environment_version), or (case_ids + environment_version)".to_string(),
            ));
        }
    };

    Ok(ValidatedCreateRun {
        name: name.to_string(),
        selection,
        max_duration_seconds: req.max_duration_seconds,
    })
}

/// 规范化请求负载指纹，用于 PostgreSQL 幂等账本同键冲突检测。
pub fn canonical_fingerprint(op: &str, payload: &Value) -> String {
    let mut hasher = Sha256::new();
    hasher.update(op.as_bytes());
    hasher.update(b"|");
    let canonical = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_string());
    hasher.update(canonical.as_bytes());
    hex::encode(hasher.finalize())
}

#[derive(Debug, Clone, Copy)]
pub struct InitialClocks {
    pub accepted_at: DateTime<Utc>,
    pub deadline_at: DateTime<Utc>,
    pub initial_queue_deadline_at: DateTime<Utc>,
}

/// 计算创建时固化的绝对截止与首次排队截止（见 14 专册 §1）。
pub fn compute_initial_clocks(now: DateTime<Utc>, max_duration_seconds: i64) -> InitialClocks {
    let deadline_at = now + Duration::seconds(max_duration_seconds);
    let queue_cap = now + Duration::seconds(P0_INITIAL_QUEUE_WAIT_SECONDS);
    let initial_queue_deadline_at = if queue_cap < deadline_at {
        queue_cap
    } else {
        deadline_at
    };
    InitialClocks {
        accepted_at: now,
        deadline_at,
        initial_queue_deadline_at,
    }
}

pub const fn is_terminal_status(status: RunStatus) -> bool {
    matches!(
        status,
        RunStatus::Completed | RunStatus::Failed | RunStatus::Cancelled | RunStatus::TimedOut
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PauseDecision {
    pub next_status: RunStatus,
    pub pause_after_reconcile: bool,
    pub release_safe_slots: bool,
}

/// 纯领域状态转换：暂停运行（14 专册 §2）。
/// 暂停绝不延长 `deadline_at`；仅对 `queued` / `running` 接受。
pub fn plan_pause_transition(
    current_status: RunStatus,
    has_in_flight_or_unknown: bool,
) -> Result<PauseDecision, AppError> {
    match current_status {
        RunStatus::Queued => Ok(PauseDecision {
            next_status: RunStatus::PausedManual,
            pause_after_reconcile: false,
            release_safe_slots: true,
        }),
        RunStatus::Running => {
            if has_in_flight_or_unknown {
                Ok(PauseDecision {
                    next_status: RunStatus::Pausing,
                    pause_after_reconcile: true,
                    release_safe_slots: false,
                })
            } else {
                Ok(PauseDecision {
                    next_status: RunStatus::PausedManual,
                    pause_after_reconcile: false,
                    release_safe_slots: true,
                })
            }
        }
        other => Err(AppError::RunStateConflict(format!(
            "cannot pause run in status '{}'",
            other.as_str()
        ))),
    }
}

/// 纯领域状态转换：续跑运行（14 专册 §2）。
/// 仅允许对 `paused_manual` 且未超过总截止的任务恢复排队；不延长 `deadline_at`。
pub fn validate_resume_transition(
    current_status: RunStatus,
    deadline_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Result<(), AppError> {
    if current_status != RunStatus::PausedManual {
        return Err(AppError::RunStateConflict(format!(
            "cannot resume run in status '{}'",
            current_status.as_str()
        )));
    }
    if let Some(deadline) = deadline_at {
        if now >= deadline {
            return Err(AppError::RunStateConflict(
                "cannot resume run after deadline_at has elapsed".to_string(),
            ));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CancelDecision {
    pub next_status: RunStatus,
    pub stop_reason: StopReason,
    pub immediate_finish: bool,
}

/// 纯领域状态转换：取消运行（14 专册 §2）。
/// 不允许取消已成功完成 (`completed`) 的任务；非终态无在途/持有资源可直接进入 `cancelled`，否则进入 `stopping`。
pub fn plan_cancel_transition(
    current_status: RunStatus,
    has_active_resources_or_inflight: bool,
) -> Result<CancelDecision, AppError> {
    if is_terminal_status(current_status) {
        return Err(AppError::RunStateConflict(format!(
            "cannot cancel terminal run in status '{}'",
            current_status.as_str()
        )));
    }
    if current_status == RunStatus::Stopping {
        return Err(AppError::RunStateConflict(
            "run is already stopping".to_string(),
        ));
    }

    if has_active_resources_or_inflight {
        Ok(CancelDecision {
            next_status: RunStatus::Stopping,
            stop_reason: StopReason::CancelRequested,
            immediate_finish: false,
        })
    } else {
        Ok(CancelDecision {
            next_status: RunStatus::Cancelled,
            stop_reason: StopReason::CancelRequested,
            immediate_finish: true,
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "resolution", rename_all = "snake_case")]
pub enum ReconcileDecision {
    Confirmed {
        outcome: String, // "passed" | "failed"
        verdict_reason: String,
    },
    NotExecuted {
        reason: String,
    },
}

#[derive(Debug, Clone)]
pub struct RunProjectionRow {
    pub test_run_id: String,
    pub tenant_id: String,
    pub project_id: String,
    pub name: String,
    pub owner_user_id: Option<String>,
    pub visibility_scope: VisibilityScope,
    pub status: RunStatus,
    pub summary_metrics: Value,
    pub created_at: DateTime<Utc>,
    pub deadline_at: Option<DateTime<Utc>>,
    pub control_version: i64,
    pub projection_version: i64,
    pub stop_reason: Option<String>,
    pub cleanup_pending: bool,
    pub updated_at: DateTime<Utc>,
}

impl RunProjectionRow {
    pub fn to_summary_dto(
        &self,
        authz: &EffectiveProjectAuthz,
        actor: &ActorContext,
    ) -> RunSummaryDto {
        let counts = extract_counts(&self.summary_metrics);
        let allowed_actions = authz.allowed_run_control_actions(
            actor,
            self.visibility_scope,
            self.owner_user_id.as_deref(),
        );

        RunSummaryDto {
            test_run_id: self.test_run_id.clone(),
            name: self.name.clone(),
            status: self.status,
            visibility_scope: self.visibility_scope,
            deadline_at: self.deadline_at,
            projection_version: self.projection_version.max(1),
            observed_at: self.updated_at,
            reason_code: self.stop_reason.clone(),
            cleanup_pending: self.cleanup_pending,
            counts,
            allowed_actions,
        }
    }

    pub fn control_etag(&self) -> String {
        format_control_etag(self.control_version.max(1))
    }
}

pub fn format_control_etag(control_version: i64) -> String {
    format!("\"ctrl-{control_version}\"")
}

pub fn parse_control_etag(raw: &str) -> Option<i64> {
    let trimmed = raw.trim().trim_matches('"');
    let num = trimmed.strip_prefix("ctrl-")?;
    num.parse::<i64>().ok()
}

pub fn extract_counts(metrics: &Value) -> RunCountsDto {
    let u = |key: &str| metrics.get(key).and_then(|v| v.as_u64()).unwrap_or(0);
    RunCountsDto {
        total: u("total"),
        passed: u("passed"),
        failed: u("failed"),
        completed: u("completed"),
        unknown: u("unknown"),
    }
}

/// 解析标准单段 HTTP `Range: bytes=start-end` 头（不支持多段，非法返回 416 INVALID_RANGE）。
pub fn parse_http_range_header(raw: &str) -> Result<ByteRange, AppError> {
    let trimmed = raw.trim();
    let spec = trimmed
        .strip_prefix("bytes=")
        .ok_or(AppError::InvalidRange)?;
    if spec.contains(',') {
        return Err(AppError::InvalidRange);
    }
    let (start_str, end_str) = spec.split_once('-').ok_or(AppError::InvalidRange)?;
    if start_str.is_empty() {
        return Err(AppError::InvalidRange);
    }
    let start = start_str
        .parse::<u64>()
        .map_err(|_| AppError::InvalidRange)?;
    let end_inclusive = if end_str.is_empty() {
        None
    } else {
        let end = end_str.parse::<u64>().map_err(|_| AppError::InvalidRange)?;
        if end < start {
            return Err(AppError::InvalidRange);
        }
        Some(end)
    };
    Ok(ByteRange {
        start,
        end_inclusive,
    })
}

pub fn format_stream_cursor(projection_version: i64, authz_revision: i64) -> String {
    format!("pv:{projection_version}:ar:{authz_revision}")
}

pub fn parse_stream_cursor(raw: &str) -> Option<(i64, i64)> {
    let rest = raw.strip_prefix("pv:")?;
    let (pv_str, ar_str) = rest.split_once(":ar:")?;
    let pv = pv_str.parse::<i64>().ok()?;
    let ar = ar_str.parse::<i64>().ok()?;
    Some((pv, ar))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_and_rejects_invalid_ranges() {
        assert_eq!(
            parse_http_range_header("bytes=0-15").unwrap(),
            ByteRange {
                start: 0,
                end_inclusive: Some(15)
            }
        );
        assert_eq!(
            parse_http_range_header("bytes=10-").unwrap(),
            ByteRange {
                start: 10,
                end_inclusive: None
            }
        );
        assert!(parse_http_range_header("bytes=15-10").is_err());
        assert!(parse_http_range_header("items=0-1").is_err());
        assert!(parse_http_range_header("bytes=0-5,6-10").is_err());
    }

    #[test]
    fn validates_create_run_mutually_exclusive_inputs() {
        let valid_cases = CreateRunRequest {
            name: "Web Smoke".to_string(),
            suite_id: None,
            case_ids: Some(vec!["tc_1".to_string(), "tc_2".to_string()]),
            release_candidate_id: None,
            environment_version: Some("test-v1".to_string()),
            max_duration_seconds: 7200,
        };
        assert!(validate_create_run(&valid_cases).is_ok());

        let invalid_combo = CreateRunRequest {
            name: "Bad Combo".to_string(),
            suite_id: None,
            case_ids: None,
            release_candidate_id: Some("rc_1".to_string()),
            environment_version: Some("test-v1".to_string()),
            max_duration_seconds: 7200,
        };
        assert!(validate_create_run(&invalid_combo).is_err());

        let invalid_duration = CreateRunRequest {
            name: "Too Long for P0".to_string(),
            suite_id: Some("suite_1".to_string()),
            case_ids: None,
            release_candidate_id: None,
            environment_version: Some("test-v1".to_string()),
            max_duration_seconds: 86_400,
        };
        assert!(validate_create_run(&invalid_duration).is_err());
    }

    #[test]
    fn lifecycle_transitions_enforce_deadlines_and_terminal_guards() {
        let now = Utc::now();
        let clocks = compute_initial_clocks(now, 600);
        assert_eq!(clocks.deadline_at, now + Duration::seconds(600));
        assert_eq!(clocks.initial_queue_deadline_at, clocks.deadline_at);

        let pause_idle = plan_pause_transition(RunStatus::Queued, false).unwrap();
        assert_eq!(pause_idle.next_status, RunStatus::PausedManual);
        assert!(pause_idle.release_safe_slots);

        let pause_inflight = plan_pause_transition(RunStatus::Running, true).unwrap();
        assert_eq!(pause_inflight.next_status, RunStatus::Pausing);
        assert!(pause_inflight.pause_after_reconcile);

        assert!(validate_resume_transition(
            RunStatus::PausedManual,
            Some(now + Duration::seconds(10)),
            now
        )
        .is_ok());
        assert!(validate_resume_transition(
            RunStatus::PausedManual,
            Some(now - Duration::seconds(1)),
            now
        )
        .is_err());
        assert!(validate_resume_transition(
            RunStatus::WaitingReconcile,
            Some(now + Duration::seconds(10)),
            now
        )
        .is_err());

        assert!(plan_cancel_transition(RunStatus::Completed, false).is_err());
        let cancel_stopping = plan_cancel_transition(RunStatus::Running, true).unwrap();
        assert_eq!(cancel_stopping.next_status, RunStatus::Stopping);
        assert!(!cancel_stopping.immediate_finish);
    }
}
