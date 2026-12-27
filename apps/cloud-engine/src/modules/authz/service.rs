use std::collections::BTreeSet;
use std::sync::Arc;

use chrono::{Duration, Utc};
use serde::Serialize;
use serde_json::json;
use shared_protocol::AuthzRevocationEvent;
use sqlx::PgPool;

use crate::error::AppError;
use crate::infra::db::{run_in_tenant_tx, TenantScope};
use crate::infra::events::EventBus;
use crate::infra::mail::{MailDelivery, MailEnvelope, MailKind};
use crate::modules::audit::{
    append_audit_log, list_and_verify_audit_logs, AuditLogRecord, NewAuditEntry,
};
use crate::modules::authz::domain::{
    compute_effective_actions, EffectiveProjectAuthz, PermissionKey, PermissionOverrideItem,
    ProjectAssignmentSpec, ProjectRole, TenantRole,
};
use crate::modules::authz::repo::{
    self, InvitationSummaryDto, ProjectMemberDto, ProjectSummaryDto,
};
use crate::modules::identity::domain::{
    generate_random_token, normalize_email, sha256_hex, ActorContext, UserActor,
};

#[derive(Debug, Clone, Serialize)]
pub struct MyPermissionsDto {
    pub tenant_id: String,
    pub project_id: String,
    pub project_role: String,
    pub authz_revision: i64,
    pub permissions: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuditLogListDto {
    pub items: Vec<AuditLogRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash_chain_valid: Option<bool>,
}

#[derive(Clone)]
pub struct AuthzService {
    pool: PgPool,
    events: EventBus,
    mail: Arc<dyn MailDelivery>,
}

#[derive(Debug, Clone)]
pub struct TenantAuthz {
    pub tenant_id: String,
    pub tenant_role: String,
    pub authz_revision: i64,
}

impl AuthzService {
    pub fn new(pool: PgPool, events: EventBus, mail: Arc<dyn MailDelivery>) -> Self {
        Self { pool, events, mail }
    }

    /// 统一租户级成员身份授权入口（适用于不依赖单个项目的租户个人设置、桌面节点与模型治理）。
    /// 非当前租户成员一律返回 `404 RESOURCE_NOT_FOUND`（不可发现）。
    pub async fn authorize_tenant(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
    ) -> Result<TenantAuthz, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let tid = tenant_id.trim();
        if tid.is_empty() {
            return Err(AppError::NotFound);
        }
        let scope = TenantScope::tenant_only(tid.to_string());
        let tid_owned = tid.to_string();
        let uid = user.user_id.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let Some(role) = repo::get_tenant_role(tx, &tid_owned, &uid).await? else {
                    return Err(AppError::NotFound);
                };
                let authz_revision = repo::get_tenant_authz_revision(tx, &tid_owned).await?;
                Ok(TenantAuthz {
                    tenant_id: tid_owned,
                    tenant_role: role.as_str().to_string(),
                    authz_revision,
                })
            })
        })
        .await
    }

    /// 统一服务端项目授权入口（12 专册 §1、§3）。
    /// - 对用户：按 `auth_resolve_user_project_tenant` 定位租户，再进入 `run_in_tenant_tx` 读取权威成员、覆写与 `authz_revision`。
    ///   非项目成员（包括仅租户管理员）一律返回 `404 RESOURCE_NOT_FOUND`（不可发现）。
    /// - 对 CI 服务身份：严格限定到 API Key 绑定的 `tenant_id` 与 `project_id`，显式映射已授予 `scopes`。
    pub async fn authorize_project(
        &self,
        actor: &ActorContext,
        project_id: &str,
    ) -> Result<EffectiveProjectAuthz, AppError> {
        match actor {
            ActorContext::User(user) => {
                let Some(tenant_id) =
                    repo::resolve_user_project_tenant(&self.pool, &user.user_id, project_id)
                        .await?
                else {
                    return Err(AppError::NotFound);
                };

                let scope = TenantScope::with_project(tenant_id.clone(), project_id.to_string());
                let uid = user.user_id.clone();
                let pid = project_id.to_string();
                run_in_tenant_tx(&self.pool, &scope, move |tx| {
                    Box::pin(async move {
                        Self::authorize_user_in_project_tx(tx, &tenant_id, &pid, &uid).await
                    })
                })
                .await
            }
            ActorContext::Ci(ci) => {
                if ci.project_id.as_deref() != Some(project_id) {
                    return Err(AppError::NotFound);
                }
                let scope = TenantScope::with_project(ci.tenant_id.clone(), project_id.to_string());
                let tid = ci.tenant_id.clone();
                let pid = project_id.to_string();
                let raw_scopes = ci.scopes.clone();

                run_in_tenant_tx(&self.pool, &scope, move |tx| {
                    Box::pin(async move {
                        if !repo::project_exists(tx, &tid, &pid).await? {
                            return Err(AppError::NotFound);
                        }
                        let revision = repo::get_tenant_authz_revision(tx, &tid).await?;
                        let mut actions = BTreeSet::new();
                        for s in raw_scopes {
                            if let Some(k) = PermissionKey::parse(&s) {
                                actions.insert(k);
                            } else if s == "test:trigger" {
                                actions.insert(PermissionKey::TestRun);
                                actions.insert(PermissionKey::TestRead);
                            }
                        }
                        Ok(EffectiveProjectAuthz {
                            tenant_id: tid,
                            project_id: pid,
                            authz_revision: revision,
                            project_role: None,
                            actions,
                        })
                    })
                })
                .await
            }
        }
    }

    /// Re-evaluate permissions for a trusted user ID in the caller's scoped transaction.
    pub(crate) async fn authorize_user_in_project_tx(
        tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
        tenant_id: &str,
        project_id: &str,
        user_id: &str,
    ) -> Result<EffectiveProjectAuthz, AppError> {
        if repo::get_tenant_role(tx, tenant_id, user_id).await?.is_none() {
            return Err(AppError::NotFound);
        }
        let Some(role) = repo::get_project_member_role(tx, tenant_id, project_id, user_id).await?
        else {
            return Err(AppError::NotFound);
        };
        let overrides =
            repo::list_project_user_overrides(tx, tenant_id, project_id, user_id).await?;
        let authz_revision = repo::get_tenant_authz_revision(tx, tenant_id).await?;
        Ok(EffectiveProjectAuthz {
            tenant_id: tenant_id.to_string(),
            project_id: project_id.to_string(),
            authz_revision,
            project_role: Some(role),
            actions: compute_effective_actions(role, &overrides, Utc::now()),
        })
    }

    /// 列出用户在指定租户下实际拥有项目成员资格的项目列表。
    /// 仅租户管理员若无 `project_members` 行，返回空数组 `[]`。
    pub async fn list_my_projects(
        &self,
        actor: &UserActor,
        tenant_id: &str,
    ) -> Result<Vec<ProjectSummaryDto>, AppError> {
        let scope = TenantScope::tenant_only(tenant_id.to_string());
        let tid = tenant_id.to_string();
        let uid = actor.user_id.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let Some(_) = repo::get_tenant_role(tx, &tid, &uid).await? else {
                    return Err(AppError::NotFound);
                };
                repo::list_member_projects(tx, &tid, &uid).await
            })
        })
        .await
    }

    /// 创建项目（仅租户 Admin/Owner）；事务内只显式加入指定初始负责人，不自动加入所有租户管理员。
    pub async fn create_project(
        &self,
        actor: &UserActor,
        tenant_id: &str,
        key_code: &str,
        name: &str,
        description: Option<String>,
        initial_maintainer_user_id: Option<String>,
    ) -> Result<ProjectSummaryDto, AppError> {
        let key_code = key_code.trim();
        let name = name.trim();
        if key_code.is_empty() || name.is_empty() {
            return Err(AppError::BadRequest(
                "key_code and name are required".to_string(),
            ));
        }

        let scope = TenantScope::tenant_only(tenant_id.to_string());
        let tid = tenant_id.to_string();
        let uid = actor.user_id.clone();
        let kc = key_code.to_string();
        let nm = name.to_string();

        let (dto, new_rev) = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let Some(trole) = repo::get_tenant_role(tx, &tid, &uid).await? else {
                    return Err(AppError::NotFound);
                };
                if !trole.can_manage_tenant() {
                    return Err(AppError::Forbidden(
                        "tenant admin/owner required to create projects".to_string(),
                    ));
                }

                let project_id = format!("prj_{}", ulid::Ulid::generate());
                let created_at =
                    repo::insert_project(tx, &tid, &project_id, &kc, &nm, description.as_deref())
                        .await?;

                let mut assigned_role = String::new();
                if let Some(ref init_uid) = initial_maintainer_user_id {
                    if repo::get_tenant_role(tx, &tid, init_uid).await?.is_none() {
                        return Err(AppError::BadRequest(
                            "initial_maintainer_user_id must be a tenant member".to_string(),
                        ));
                    }
                    repo::upsert_project_member(tx, &tid, &project_id, init_uid, "maintainer")
                        .await?;
                    if init_uid == &uid {
                        assigned_role = "maintainer".to_string();
                    }
                }

                let new_rev = repo::bump_tenant_authz_revision(tx, &tid, None).await?;
                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: Some(&project_id),
                        actor_id: &uid,
                        actor_type: "user",
                        action: "project.create",
                        target_type: "project",
                        target_id: &project_id,
                        detail: json!({
                            "key_code": kc,
                            "initial_maintainer_user_id": initial_maintainer_user_id,
                            "authz_revision": new_rev
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                Ok((
                    ProjectSummaryDto {
                        id: project_id,
                        key_code: kc,
                        name: nm,
                        description,
                        project_role: assigned_role,
                        created_at,
                    },
                    new_rev,
                ))
            })
        })
        .await?;

        self.events
            .publish_revocation(AuthzRevocationEvent {
                tenant_id: tenant_id.to_string(),
                project_id: Some(dto.id.clone()),
                user_id: None,
                authz_revision: new_rev,
            })
            .await;

        Ok(dto)
    }

    /// 发起租户邀请（仅租户 Admin/Owner；可附显式项目分配，列表绝不返回邀请码）。
    pub async fn create_invitation(
        &self,
        actor: &UserActor,
        tenant_id: &str,
        email: &str,
        tenant_role: TenantRole,
        project_assignments: Vec<ProjectAssignmentSpec>,
    ) -> Result<InvitationSummaryDto, AppError> {
        let email_norm = normalize_email(email)?;
        let raw_code = generate_random_token(24);
        let verifier_ref = sha256_hex(&raw_code);
        let inv_id = format!("inv_{}", ulid::Ulid::generate());
        let expires_at = Utc::now() + Duration::days(7);

        let scope = TenantScope::tenant_only(tenant_id.to_string());
        let tid = tenant_id.to_string();
        let uid = actor.user_id.clone();
        let email_for_tx = email_norm.clone();
        let inv_id_for_tx = inv_id.clone();
        let verifier_for_tx = verifier_ref.clone();
        let assignments_for_tx = project_assignments.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let Some(actor_role) = repo::get_tenant_role(tx, &tid, &uid).await? else {
                    return Err(AppError::NotFound);
                };
                if !actor_role.can_assign_tenant_role(tenant_role) {
                    return Err(AppError::Forbidden(
                        "not allowed to grant requested tenant_role".to_string(),
                    ));
                }

                // 若附带项目分配，验证目标项目归属于本租户且操作者有该项目的成员管理权（防止仅租户 Admin 绕过项目边界）
                for assign in &assignments_for_tx {
                    if !repo::project_exists(tx, &tid, &assign.project_id).await? {
                        return Err(AppError::BadRequest(format!(
                            "unknown project_id '{}'",
                            assign.project_id
                        )));
                    }
                    let actor_proj_role =
                        repo::get_project_member_role(tx, &tid, &assign.project_id, &uid).await?;
                    let can_assign_proj = match actor_proj_role {
                        Some(r) => {
                            let ov = repo::list_project_user_overrides(
                                tx,
                                &tid,
                                &assign.project_id,
                                &uid,
                            )
                            .await?;
                            compute_effective_actions(r, &ov, Utc::now())
                                .contains(&PermissionKey::ProjectMembersManage)
                        }
                        None => false,
                    };
                    if !can_assign_proj {
                        return Err(AppError::Forbidden(format!(
                            "missing project.members.manage on project '{}'",
                            assign.project_id
                        )));
                    }
                }

                let assignments_json = serde_json::to_value(&assignments_for_tx)
                    .map_err(|e| AppError::Internal(e.into()))?;

                repo::insert_invitation(
                    tx,
                    repo::NewInvitationParams {
                        id: &inv_id_for_tx,
                        tenant_id: &tid,
                        email: &email_for_tx,
                        tenant_role: tenant_role.as_str(),
                        verifier_ref: &verifier_for_tx,
                        invited_by: &uid,
                        expires_at,
                        project_assignments: &assignments_json,
                    },
                )
                .await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: None,
                        actor_id: &uid,
                        actor_type: "user",
                        action: "tenant.invitation.create",
                        target_type: "tenant_invitation",
                        target_id: &inv_id_for_tx,
                        detail: json!({
                            "tenant_role": tenant_role.as_str(),
                            "project_assignment_count": assignments_for_tx.len()
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                Ok(())
            })
        })
        .await?;

        self.mail
            .send(MailEnvelope {
                to: email_norm.clone(),
                kind: MailKind::TenantInvitation,
                subject: "AI Workbench workspace invitation".to_string(),
                challenge_id: inv_id.clone(),
                proof: raw_code,
            })
            .await
            .map_err(|e| AppError::ServiceUnavailable(format!("mail delivery failed: {e}")))?;

        Ok(InvitationSummaryDto {
            id: inv_id,
            email: email_norm,
            tenant_role: tenant_role.as_str().to_string(),
            project_assignments,
            expires_at,
            accepted_at: None,
            revoked_at: None,
        })
    }

    pub async fn list_invitations(
        &self,
        actor: &UserActor,
        tenant_id: &str,
    ) -> Result<Vec<InvitationSummaryDto>, AppError> {
        let scope = TenantScope::tenant_only(tenant_id.to_string());
        let tid = tenant_id.to_string();
        let uid = actor.user_id.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let Some(role) = repo::get_tenant_role(tx, &tid, &uid).await? else {
                    return Err(AppError::NotFound);
                };
                if !role.can_manage_tenant() {
                    return Err(AppError::Forbidden(
                        "tenant admin/owner required".to_string(),
                    ));
                }
                repo::list_invitations(tx, &tid).await
            })
        })
        .await
    }

    /// 邮箱已验证的用户显式接受邀请（强校验本人邮箱匹配、单次消费、未过期、未撤销）。
    pub async fn accept_invitation(
        &self,
        actor: &UserActor,
        raw_invitation_code: &str,
    ) -> Result<(String, Vec<ProjectAssignmentSpec>), AppError> {
        let code = raw_invitation_code.trim();
        if code.is_empty() {
            return Err(AppError::InvitationInvalid);
        }
        let verifier = sha256_hex(code);
        let Some(tenant_id) = repo::resolve_invitation_tenant(&self.pool, &verifier).await? else {
            return Err(AppError::InvitationInvalid);
        };

        let scope = TenantScope::tenant_only(tenant_id.clone());
        let tid = tenant_id.clone();
        let uid = actor.user_id.clone();
        let user_email_lower = actor.email.trim().to_lowercase();

        let (assignments, new_rev) = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let Some(inv) = repo::lock_invitation_by_verifier(tx, &tid, &verifier).await?
                else {
                    return Err(AppError::InvitationInvalid);
                };

                let now: (chrono::DateTime<Utc>,) =
                    sqlx::query_as("SELECT NOW()").fetch_one(&mut **tx).await?;
                if inv.accepted_at.is_some()
                    || inv.revoked_at.is_some()
                    || inv.expires_at <= now.0
                    || inv.email.trim().to_lowercase() != user_email_lower
                {
                    return Err(AppError::InvitationInvalid);
                }

                repo::mark_invitation_accepted(tx, &tid, &inv.id).await?;
                repo::upsert_tenant_member(tx, &tid, &uid, &inv.tenant_role).await?;

                let assignments: Vec<ProjectAssignmentSpec> =
                    serde_json::from_value(inv.project_assignments).unwrap_or_default();
                for assign in &assignments {
                    if repo::project_exists(tx, &tid, &assign.project_id).await? {
                        repo::upsert_project_member(
                            tx,
                            &tid,
                            &assign.project_id,
                            &uid,
                            assign.project_role.as_str(),
                        )
                        .await?;
                    }
                }

                let new_rev = repo::bump_tenant_authz_revision(tx, &tid, None).await?;
                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: None,
                        actor_id: &uid,
                        actor_type: "user",
                        action: "tenant.invitation.accept",
                        target_type: "tenant_invitation",
                        target_id: &inv.id,
                        detail: json!({
                            "tenant_role": inv.tenant_role,
                            "assigned_projects": assignments.iter().map(|a| &a.project_id).collect::<Vec<_>>(),
                            "authz_revision": new_rev
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                Ok((assignments, new_rev))
            })
        })
        .await?;

        self.events
            .publish_revocation(AuthzRevocationEvent {
                tenant_id: tenant_id.clone(),
                project_id: None,
                user_id: Some(actor.user_id.clone()),
                authz_revision: new_rev,
            })
            .await;

        Ok((tenant_id, assignments))
    }

    pub async fn get_my_permissions(
        &self,
        actor: &UserActor,
        project_id: &str,
    ) -> Result<MyPermissionsDto, AppError> {
        let authz = self
            .authorize_project(&ActorContext::User(actor.clone()), project_id)
            .await?;
        Ok(MyPermissionsDto {
            tenant_id: authz.tenant_id,
            project_id: authz.project_id,
            project_role: authz
                .project_role
                .map(|r| r.as_str().to_string())
                .unwrap_or_default(),
            authz_revision: authz.authz_revision,
            permissions: authz
                .actions
                .into_iter()
                .map(|k| k.as_str().to_string())
                .collect(),
        })
    }

    pub async fn list_project_members(
        &self,
        actor: &UserActor,
        project_id: &str,
    ) -> Result<(i64, Vec<ProjectMemberDto>), AppError> {
        let authz = self
            .authorize_project(&ActorContext::User(actor.clone()), project_id)
            .await?;
        authz.require_action(PermissionKey::ProjectMembersManage)?;

        let scope = TenantScope::with_project(authz.tenant_id.clone(), project_id.to_string());
        let tid = authz.tenant_id;
        let pid = project_id.to_string();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let rev = repo::get_tenant_authz_revision(tx, &tid).await?;
                let members = repo::list_project_members(tx, &tid, &pid).await?;
                Ok((rev, members))
            })
        })
        .await
    }

    /// 新增或更新项目成员角色（需 `project.members.manage` 与 `If-Match` / `If-None-Match: *`，禁止自行提权）。
    pub async fn upsert_project_member(
        &self,
        actor: &UserActor,
        project_id: &str,
        target_user_id: &str,
        project_role: ProjectRole,
        expected_revision: Option<i64>,
        allow_create_if_none_match: bool,
    ) -> Result<i64, AppError> {
        let authz = self
            .authorize_project(&ActorContext::User(actor.clone()), project_id)
            .await?;
        authz.require_action(PermissionKey::ProjectMembersManage)?;

        if target_user_id == actor.user_id && authz.project_role != Some(ProjectRole::Maintainer) {
            return Err(AppError::Forbidden(
                "cannot escalate own project role".to_string(),
            ));
        }
        if expected_revision.is_none() && !allow_create_if_none_match {
            return Err(AppError::PreconditionRequired(
                "If-Match or If-None-Match: * is required".to_string(),
            ));
        }

        let scope = TenantScope::with_project(authz.tenant_id.clone(), project_id.to_string());
        let tid = authz.tenant_id.clone();
        let pid = project_id.to_string();
        let actor_uid = actor.user_id.clone();
        let target_uid = target_user_id.to_string();

        let new_rev = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                if repo::get_tenant_role(tx, &tid, &target_uid)
                    .await?
                    .is_none()
                {
                    return Err(AppError::BadRequest(
                        "target user is not a member of this tenant".to_string(),
                    ));
                }

                let existing = repo::get_project_member_role(tx, &tid, &pid, &target_uid).await?;
                if allow_create_if_none_match && existing.is_some() {
                    return Err(AppError::PreconditionFailed);
                }

                let new_rev = repo::bump_tenant_authz_revision(tx, &tid, expected_revision).await?;
                repo::upsert_project_member(tx, &tid, &pid, &target_uid, project_role.as_str())
                    .await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: Some(&pid),
                        actor_id: &actor_uid,
                        actor_type: "user",
                        action: "project.member.upsert",
                        target_type: "project_member",
                        target_id: &target_uid,
                        detail: json!({
                            "old_role": existing.map(|r| r.as_str()),
                            "new_role": project_role.as_str(),
                            "authz_revision": new_rev
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                Ok(new_rev)
            })
        })
        .await?;

        self.events
            .publish_revocation(AuthzRevocationEvent {
                tenant_id: authz.tenant_id,
                project_id: Some(project_id.to_string()),
                user_id: Some(target_user_id.to_string()),
                authz_revision: new_rev,
            })
            .await;

        Ok(new_rev)
    }

    /// 移除项目成员：级联删除逐用户权限覆写、递增 `authz_revision`、记审计并立即广播撤权断开旧流/下载。
    pub async fn remove_project_member(
        &self,
        actor: &UserActor,
        project_id: &str,
        target_user_id: &str,
        expected_revision: i64,
    ) -> Result<i64, AppError> {
        let authz = self
            .authorize_project(&ActorContext::User(actor.clone()), project_id)
            .await?;
        authz.require_action(PermissionKey::ProjectMembersManage)?;

        let scope = TenantScope::with_project(authz.tenant_id.clone(), project_id.to_string());
        let tid = authz.tenant_id.clone();
        let pid = project_id.to_string();
        let actor_uid = actor.user_id.clone();
        let target_uid = target_user_id.to_string();

        let new_rev = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let old_role = repo::get_project_member_role(tx, &tid, &pid, &target_uid).await?;
                let removed = repo::delete_project_member(tx, &tid, &pid, &target_uid).await?;
                if !removed {
                    return Err(AppError::NotFound);
                }

                let new_rev =
                    repo::bump_tenant_authz_revision(tx, &tid, Some(expected_revision)).await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: Some(&pid),
                        actor_id: &actor_uid,
                        actor_type: "user",
                        action: "project.member.remove",
                        target_type: "project_member",
                        target_id: &target_uid,
                        detail: json!({
                            "old_role": old_role.map(|r| r.as_str()),
                            "authz_revision": new_rev
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                Ok(new_rev)
            })
        })
        .await?;

        self.events
            .publish_revocation(AuthzRevocationEvent {
                tenant_id: authz.tenant_id,
                project_id: Some(project_id.to_string()),
                user_id: Some(target_user_id.to_string()),
                authz_revision: new_rev,
            })
            .await;

        Ok(new_rev)
    }

    pub async fn get_member_permissions(
        &self,
        actor: &UserActor,
        project_id: &str,
        target_user_id: &str,
    ) -> Result<(i64, Vec<PermissionOverrideItem>), AppError> {
        let authz = self
            .authorize_project(&ActorContext::User(actor.clone()), project_id)
            .await?;
        authz.require_action(PermissionKey::ProjectPermissionsManage)?;

        let scope = TenantScope::with_project(authz.tenant_id.clone(), project_id.to_string());
        let tid = authz.tenant_id;
        let pid = project_id.to_string();
        let target_uid = target_user_id.to_string();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                if repo::get_project_member_role(tx, &tid, &pid, &target_uid)
                    .await?
                    .is_none()
                {
                    return Err(AppError::NotFound);
                }
                let rev = repo::get_tenant_authz_revision(tx, &tid).await?;
                let overrides =
                    repo::list_project_user_overrides(tx, &tid, &pid, &target_uid).await?;
                Ok((rev, overrides))
            })
        })
        .await
    }

    pub async fn replace_member_permissions(
        &self,
        actor: &UserActor,
        project_id: &str,
        target_user_id: &str,
        overrides: Vec<PermissionOverrideItem>,
        reason: &str,
        expected_revision: i64,
    ) -> Result<i64, AppError> {
        let reason = reason.trim();
        if reason.is_empty() {
            return Err(AppError::BadRequest(
                "non-empty reason is required for permission changes".to_string(),
            ));
        }

        let authz = self
            .authorize_project(&ActorContext::User(actor.clone()), project_id)
            .await?;
        authz.require_action(PermissionKey::ProjectPermissionsManage)?;

        for item in &overrides {
            if !item.permission_key.is_project_delegatable() {
                return Err(AppError::Forbidden(format!(
                    "permission '{}' is not delegatable via user override",
                    item.permission_key.as_str()
                )));
            }
            if item.effect == crate::modules::authz::domain::OverrideEffect::Allow
                && !authz.has_action(item.permission_key)
            {
                return Err(AppError::Forbidden(format!(
                    "cannot delegate permission '{}' that caller does not hold",
                    item.permission_key.as_str()
                )));
            }
        }

        if target_user_id == actor.user_id
            && overrides
                .iter()
                .any(|o| o.effect == crate::modules::authz::domain::OverrideEffect::Allow)
        {
            return Err(AppError::Forbidden(
                "cannot self-grant allow overrides".to_string(),
            ));
        }

        let scope = TenantScope::with_project(authz.tenant_id.clone(), project_id.to_string());
        let tid = authz.tenant_id.clone();
        let pid = project_id.to_string();
        let actor_uid = actor.user_id.clone();
        let target_uid = target_user_id.to_string();
        let reason_owned = reason.to_string();

        let new_rev = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                if repo::get_project_member_role(tx, &tid, &pid, &target_uid)
                    .await?
                    .is_none()
                {
                    return Err(AppError::NotFound);
                }

                let old_overrides =
                    repo::list_project_user_overrides(tx, &tid, &pid, &target_uid).await?;
                let new_rev =
                    repo::bump_tenant_authz_revision(tx, &tid, Some(expected_revision)).await?;

                repo::replace_project_user_overrides(
                    tx,
                    &tid,
                    &pid,
                    &target_uid,
                    &actor_uid,
                    &reason_owned,
                    &overrides,
                )
                .await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: Some(&pid),
                        actor_id: &actor_uid,
                        actor_type: "user",
                        action: "project.member.permissions.replace",
                        target_type: "project_member",
                        target_id: &target_uid,
                        detail: json!({
                            "reason": reason_owned,
                            "old_overrides": old_overrides,
                            "new_overrides": overrides,
                            "authz_revision": new_rev
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                Ok(new_rev)
            })
        })
        .await?;

        self.events
            .publish_revocation(AuthzRevocationEvent {
                tenant_id: authz.tenant_id,
                project_id: Some(project_id.to_string()),
                user_id: Some(target_user_id.to_string()),
                authz_revision: new_rev,
            })
            .await;

        Ok(new_rev)
    }

    pub async fn list_audit_logs(
        &self,
        actor: &UserActor,
        tenant_id: &str,
        limit: i64,
        verify_hash_chain: bool,
    ) -> Result<AuditLogListDto, AppError> {
        let scope = TenantScope::tenant_only(tenant_id.to_string());
        let tid = tenant_id.to_string();
        let uid = actor.user_id.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let Some(role) = repo::get_tenant_role(tx, &tid, &uid).await? else {
                    return Err(AppError::NotFound);
                };
                if !role.can_manage_tenant() {
                    return Err(AppError::Forbidden(
                        "tenant admin/owner required for audit logs".to_string(),
                    ));
                }
                let (items, hash_chain_valid) =
                    list_and_verify_audit_logs(tx, &tid, limit, verify_hash_chain).await?;
                Ok(AuditLogListDto {
                    items,
                    hash_chain_valid,
                })
            })
        })
        .await
    }
}
