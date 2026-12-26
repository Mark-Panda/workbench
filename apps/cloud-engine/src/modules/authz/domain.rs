use std::collections::BTreeSet;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{DateTime, Utc};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use shared_protocol::VisibilityScope;

use crate::error::AppError;
use crate::modules::identity::domain::ActorContext;

type HmacSha256 = Hmac<Sha256>;

/// 服务端稳定动作权限字典（见 12 专册 §1 与 p0-test-runs.openapi.yaml）。
/// 严禁把 Viewer/QA/Admin 当作无边界全局放行等级。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PermissionKey {
    #[serde(rename = "requirements.read")]
    RequirementsRead,
    #[serde(rename = "requirements.edit")]
    RequirementsEdit,
    #[serde(rename = "requirements.baseline.approve")]
    RequirementsBaselineApprove,
    #[serde(rename = "test.read")]
    TestRead,
    #[serde(rename = "test.run")]
    TestRun,
    #[serde(rename = "test.run.pause")]
    TestRunPause,
    #[serde(rename = "test.run.resume")]
    TestRunResume,
    #[serde(rename = "test.run.cancel")]
    TestRunCancel,
    #[serde(rename = "test.evidence.read")]
    TestEvidenceRead,
    #[serde(rename = "test.evidence.download")]
    TestEvidenceDownload,
    #[serde(rename = "test.share")]
    TestShare,
    #[serde(rename = "delivery.read")]
    DeliveryRead,
    #[serde(rename = "delivery.policy.edit")]
    DeliveryPolicyEdit,
    #[serde(rename = "delivery.gate.verify")]
    DeliveryGateVerify,
    #[serde(rename = "device.takeover")]
    DeviceTakeover,
    #[serde(rename = "project.members.manage")]
    ProjectMembersManage,
    #[serde(rename = "project.permissions.manage")]
    ProjectPermissionsManage,
}

impl PermissionKey {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "requirements.read" => Some(Self::RequirementsRead),
            "requirements.edit" => Some(Self::RequirementsEdit),
            "requirements.baseline.approve" => Some(Self::RequirementsBaselineApprove),
            "test.read" => Some(Self::TestRead),
            "test.run" => Some(Self::TestRun),
            "test.run.pause" => Some(Self::TestRunPause),
            "test.run.resume" => Some(Self::TestRunResume),
            "test.run.cancel" => Some(Self::TestRunCancel),
            "test.evidence.read" => Some(Self::TestEvidenceRead),
            "test.evidence.download" => Some(Self::TestEvidenceDownload),
            "test.share" => Some(Self::TestShare),
            "delivery.read" => Some(Self::DeliveryRead),
            "delivery.policy.edit" => Some(Self::DeliveryPolicyEdit),
            "delivery.gate.verify" => Some(Self::DeliveryGateVerify),
            "device.takeover" => Some(Self::DeviceTakeover),
            "project.members.manage" => Some(Self::ProjectMembersManage),
            "project.permissions.manage" => Some(Self::ProjectPermissionsManage),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RequirementsRead => "requirements.read",
            Self::RequirementsEdit => "requirements.edit",
            Self::RequirementsBaselineApprove => "requirements.baseline.approve",
            Self::TestRead => "test.read",
            Self::TestRun => "test.run",
            Self::TestRunPause => "test.run.pause",
            Self::TestRunResume => "test.run.resume",
            Self::TestRunCancel => "test.run.cancel",
            Self::TestEvidenceRead => "test.evidence.read",
            Self::TestEvidenceDownload => "test.evidence.download",
            Self::TestShare => "test.share",
            Self::DeliveryRead => "delivery.read",
            Self::DeliveryPolicyEdit => "delivery.policy.edit",
            Self::DeliveryGateVerify => "delivery.gate.verify",
            Self::DeviceTakeover => "device.takeover",
            Self::ProjectMembersManage => "project.members.manage",
            Self::ProjectPermissionsManage => "project.permissions.manage",
        }
    }

    /// 租户管理、生产审批、凭据等保留专门授权流程，不可通过普通项目用户覆写授予。
    pub const fn is_project_delegatable(self) -> bool {
        !matches!(self, Self::DeliveryGateVerify)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TenantRole {
    Owner,
    Admin,
    Member,
    Viewer,
}

impl TenantRole {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "owner" => Some(Self::Owner),
            "admin" => Some(Self::Admin),
            "member" => Some(Self::Member),
            "viewer" => Some(Self::Viewer),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Admin => "admin",
            Self::Member => "member",
            Self::Viewer => "viewer",
        }
    }

    /// 租户管理角色仅管理组织设置、成员与邀请，不自动获得任何项目成员身份或业务正文查看权。
    pub const fn can_manage_tenant(self) -> bool {
        matches!(self, Self::Owner | Self::Admin)
    }

    /// 防止角色授予越权：Admin 不可授予 Owner。
    pub const fn can_assign_tenant_role(self, target: TenantRole) -> bool {
        match self {
            Self::Owner => true,
            Self::Admin => !matches!(target, Self::Owner),
            Self::Member | Self::Viewer => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectRole {
    Maintainer,
    Developer,
    Qa,
    Sre,
    Viewer,
}

impl ProjectRole {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "maintainer" => Some(Self::Maintainer),
            "developer" => Some(Self::Developer),
            "qa" => Some(Self::Qa),
            "sre" => Some(Self::Sre),
            "viewer" => Some(Self::Viewer),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Maintainer => "maintainer",
            Self::Developer => "developer",
            Self::Qa => "qa",
            Self::Sre => "sre",
            Self::Viewer => "viewer",
        }
    }

    /// 项目角色作为默认动作模板，仍受显式拒绝、资源归属与环境策略收窄。
    pub fn default_permissions(self) -> BTreeSet<PermissionKey> {
        use PermissionKey::*;
        match self {
            Self::Viewer => [RequirementsRead, TestRead, DeliveryRead]
                .into_iter()
                .collect(),
            Self::Qa => [
                RequirementsRead,
                TestRead,
                TestRun,
                TestRunPause,
                TestRunResume,
                TestRunCancel,
                TestEvidenceRead,
                TestEvidenceDownload,
                DeliveryRead,
            ]
            .into_iter()
            .collect(),
            Self::Developer => [
                RequirementsRead,
                RequirementsEdit,
                TestRead,
                TestRun,
                TestRunPause,
                TestRunResume,
                TestRunCancel,
                TestEvidenceRead,
                DeliveryRead,
            ]
            .into_iter()
            .collect(),
            Self::Sre => [RequirementsRead, TestRead, TestEvidenceRead, DeliveryRead]
                .into_iter()
                .collect(),
            Self::Maintainer => [
                RequirementsRead,
                RequirementsEdit,
                RequirementsBaselineApprove,
                TestRead,
                TestRun,
                TestRunPause,
                TestRunResume,
                TestRunCancel,
                TestEvidenceRead,
                TestEvidenceDownload,
                TestShare,
                DeliveryRead,
                DeliveryPolicyEdit,
                DeviceTakeover,
                ProjectMembersManage,
                ProjectPermissionsManage,
            ]
            .into_iter()
            .collect(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverrideEffect {
    Allow,
    Deny,
}

impl OverrideEffect {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "allow" => Some(Self::Allow),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionOverrideItem {
    pub permission_key: PermissionKey,
    pub effect: OverrideEffect,
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectAssignmentSpec {
    pub project_id: String,
    pub project_role: ProjectRole,
}

/// 实时计算后的项目级有效授权上下文。
#[derive(Debug, Clone)]
pub struct EffectiveProjectAuthz {
    pub tenant_id: String,
    pub project_id: String,
    pub authz_revision: i64,
    pub project_role: Option<ProjectRole>,
    pub actions: BTreeSet<PermissionKey>,
}

/// 纯领域规则：计算 `角色模板 + 有效显式允许 - 有效显式拒绝`（显式拒绝优先）。
pub fn compute_effective_actions(
    role: ProjectRole,
    overrides: &[PermissionOverrideItem],
    now: DateTime<Utc>,
) -> BTreeSet<PermissionKey> {
    let mut actions = role.default_permissions();
    let mut denies = BTreeSet::new();

    for ov in overrides {
        if let Some(exp) = ov.expires_at {
            if exp <= now {
                continue;
            }
        }
        if !ov.permission_key.is_project_delegatable() {
            continue;
        }
        match ov.effect {
            OverrideEffect::Allow => {
                actions.insert(ov.permission_key);
            }
            OverrideEffect::Deny => {
                denies.insert(ov.permission_key);
            }
        }
    }

    for denied in denies {
        actions.remove(&denied);
    }
    actions
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceAccessError {
    /// 资源不存在或对调用者不可发现 -> 必须返回 404 RESOURCE_NOT_FOUND
    NotDiscoverable,
    /// 资源对调用者可见但缺少指定操作权限 -> 返回 403 RBAC_PERMISSION_DENIED
    Forbidden,
}

impl EffectiveProjectAuthz {
    pub fn has_action(&self, key: PermissionKey) -> bool {
        self.actions.contains(&key)
    }

    pub fn require_action(&self, key: PermissionKey) -> Result<(), AppError> {
        if self.has_action(key) {
            Ok(())
        } else {
            Err(AppError::Forbidden(format!(
                "missing required permission '{}'",
                key.as_str()
            )))
        }
    }

    /// 校验运行资源是否可被当前主体发现（`private` 仅归属本人可见；CI 永不可访问用户私有运行）。
    pub fn can_discover_run(
        &self,
        actor: &ActorContext,
        visibility: VisibilityScope,
        owner_user_id: Option<&str>,
    ) -> bool {
        match visibility {
            VisibilityScope::Project => true,
            VisibilityScope::Private => match actor {
                ActorContext::User(u) => owner_user_id == Some(u.user_id.as_str()),
                ActorContext::Ci(_) => false,
            },
        }
    }

    pub fn check_run_action(
        &self,
        actor: &ActorContext,
        visibility: VisibilityScope,
        owner_user_id: Option<&str>,
        required_action: PermissionKey,
    ) -> Result<(), ResourceAccessError> {
        if !self.can_discover_run(actor, visibility, owner_user_id) {
            return Err(ResourceAccessError::NotDiscoverable);
        }
        if !self.has_action(required_action) {
            return Err(ResourceAccessError::Forbidden);
        }
        Ok(())
    }

    pub fn allowed_run_control_actions(
        &self,
        actor: &ActorContext,
        visibility: VisibilityScope,
        owner_user_id: Option<&str>,
    ) -> Vec<String> {
        if !self.can_discover_run(actor, visibility, owner_user_id) {
            return Vec::new();
        }
        let candidates = [
            PermissionKey::TestRunPause,
            PermissionKey::TestRunResume,
            PermissionKey::TestRunCancel,
        ];
        candidates
            .into_iter()
            .filter(|k| self.has_action(*k))
            .map(|k| k.as_str().to_string())
            .collect()
    }
}

/// 绑定主体、租户、项目与 `authz_revision` 的防篡改分页游标（见 12 专册 §3）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoundListCursor {
    pub actor_kind: String,
    pub actor_id: String,
    pub tenant_id: String,
    pub project_id: String,
    pub authz_revision: i64,
    pub created_at_micros: i64,
    pub last_id: String,
}

impl BoundListCursor {
    pub fn encode(&self, secret: &str) -> Result<String, AppError> {
        let payload = serde_json::to_vec(self)
            .map_err(|e| AppError::Internal(anyhow::anyhow!("cursor serialize failed: {e}")))?;
        let mut mac = HmacSha256::new_from_slice(secret.as_bytes())
            .map_err(|e| AppError::Internal(anyhow::anyhow!("hmac init failed: {e}")))?;
        mac.update(&payload);
        let sig = mac.finalize().into_bytes();
        Ok(format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(&payload),
            URL_SAFE_NO_PAD.encode(sig)
        ))
    }

    pub fn decode_and_verify(
        raw: &str,
        secret: &str,
        expected_actor_kind: &str,
        expected_actor_id: &str,
        expected_tenant_id: &str,
        expected_project_id: &str,
        expected_authz_revision: i64,
    ) -> Result<Self, AppError> {
        let (payload_b64, sig_b64) = raw.split_once('.').ok_or(AppError::CursorStale)?;
        let payload = URL_SAFE_NO_PAD
            .decode(payload_b64)
            .map_err(|_| AppError::CursorStale)?;
        let sig = URL_SAFE_NO_PAD
            .decode(sig_b64)
            .map_err(|_| AppError::CursorStale)?;

        let mut mac = HmacSha256::new_from_slice(secret.as_bytes())
            .map_err(|e| AppError::Internal(anyhow::anyhow!("hmac init failed: {e}")))?;
        mac.update(&payload);
        mac.verify_slice(&sig).map_err(|_| AppError::CursorStale)?;

        let cursor: Self = serde_json::from_slice(&payload).map_err(|_| AppError::CursorStale)?;

        if cursor.actor_kind != expected_actor_kind
            || cursor.actor_id != expected_actor_id
            || cursor.tenant_id != expected_tenant_id
            || cursor.project_id != expected_project_id
            || cursor.authz_revision != expected_authz_revision
        {
            return Err(AppError::CursorStale);
        }
        Ok(cursor)
    }
}

pub fn format_revision_etag(revision: i64) -> String {
    format!("\"rev-{revision}\"")
}

pub fn parse_revision_etag(raw: &str) -> Option<i64> {
    let trimmed = raw.trim().trim_matches('"');
    let num = trimmed.strip_prefix("rev-")?;
    num.parse::<i64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::identity::domain::{CiActor, UserActor};
    use chrono::Duration;

    #[test]
    fn explicit_deny_overrides_role_and_allow() {
        let now = Utc::now();
        let overrides = vec![
            PermissionOverrideItem {
                permission_key: PermissionKey::TestEvidenceDownload,
                effect: OverrideEffect::Deny,
                expires_at: None,
            },
            PermissionOverrideItem {
                permission_key: PermissionKey::DeviceTakeover,
                effect: OverrideEffect::Allow,
                expires_at: Some(now + Duration::hours(1)),
            },
            PermissionOverrideItem {
                permission_key: PermissionKey::TestShare,
                effect: OverrideEffect::Allow,
                expires_at: Some(now - Duration::seconds(5)),
            },
        ];

        let effective = compute_effective_actions(ProjectRole::Qa, &overrides, now);
        assert!(effective.contains(&PermissionKey::TestRead));
        assert!(!effective.contains(&PermissionKey::TestEvidenceDownload));
        assert!(effective.contains(&PermissionKey::DeviceTakeover));
        assert!(!effective.contains(&PermissionKey::TestShare));
    }

    #[test]
    fn private_run_is_only_discoverable_by_owner_never_by_ci_or_peer() {
        let authz = EffectiveProjectAuthz {
            tenant_id: "ten_1".to_string(),
            project_id: "prj_1".to_string(),
            authz_revision: 1,
            project_role: Some(ProjectRole::Qa),
            actions: ProjectRole::Qa.default_permissions(),
        };

        let user_a = ActorContext::User(UserActor {
            user_id: "usr_a".to_string(),
            email: "a@example.com".to_string(),
            display_name: "A".to_string(),
            session_id: "ses_1".to_string(),
            family_id: "fam_1".to_string(),
        });
        let user_b = ActorContext::User(UserActor {
            user_id: "usr_b".to_string(),
            email: "b@example.com".to_string(),
            display_name: "B".to_string(),
            session_id: "ses_2".to_string(),
            family_id: "fam_2".to_string(),
        });
        let ci = ActorContext::Ci(CiActor {
            api_key_id: "key_1".to_string(),
            tenant_id: "ten_1".to_string(),
            project_id: Some("prj_1".to_string()),
            scopes: vec!["test.read".to_string()],
        });

        assert_eq!(
            authz.check_run_action(
                &user_a,
                VisibilityScope::Private,
                Some("usr_a"),
                PermissionKey::TestRead
            ),
            Ok(())
        );
        assert_eq!(
            authz.check_run_action(
                &user_b,
                VisibilityScope::Private,
                Some("usr_a"),
                PermissionKey::TestRead
            ),
            Err(ResourceAccessError::NotDiscoverable)
        );
        assert_eq!(
            authz.check_run_action(
                &ci,
                VisibilityScope::Private,
                Some("usr_a"),
                PermissionKey::TestRead
            ),
            Err(ResourceAccessError::NotDiscoverable)
        );
        assert_eq!(
            authz.check_run_action(
                &user_b,
                VisibilityScope::Project,
                Some("usr_a"),
                PermissionKey::TestRead
            ),
            Ok(())
        );
    }

    #[test]
    fn signed_cursor_rejects_stale_revision_or_other_actor() {
        let cursor = BoundListCursor {
            actor_kind: "user".to_string(),
            actor_id: "usr_a".to_string(),
            tenant_id: "ten_1".to_string(),
            project_id: "prj_1".to_string(),
            authz_revision: 3,
            created_at_micros: 1_700_000_000_000_000,
            last_id: "trun_1".to_string(),
        };
        let encoded = cursor.encode("test-secret").expect("encode");
        assert!(BoundListCursor::decode_and_verify(
            &encoded,
            "test-secret",
            "user",
            "usr_a",
            "ten_1",
            "prj_1",
            3
        )
        .is_ok());
        assert!(BoundListCursor::decode_and_verify(
            &encoded,
            "test-secret",
            "user",
            "usr_a",
            "ten_1",
            "prj_1",
            4
        )
        .is_err());
        assert!(BoundListCursor::decode_and_verify(
            &encoded,
            "test-secret",
            "user",
            "usr_b",
            "ten_1",
            "prj_1",
            3
        )
        .is_err());
    }
}
