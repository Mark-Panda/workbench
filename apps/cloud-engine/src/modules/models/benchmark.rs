use std::time::{Duration, Instant};

use adk_rust::eval::criteria::{ResponseMatchConfig, SimilarityAlgorithm};
use adk_rust::eval::scoring::ResponseScorer;
use adk_rust::futures::{future::join_all, StreamExt};
use adk_rust::{Content, GenerateContentConfig, Llm, LlmRequest, Part};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::ModelManagementService;
use crate::error::AppError;
use crate::infra::db::{run_in_tenant_tx, TenantScope};
use crate::modules::agent_ops::compaction::build_adk_llm_for_provider;
use crate::modules::identity::domain::ActorContext;

const SUITE_VERSION: &str = "synthetic_text_v1";
const CASES: [(&str, &str, &str); 3] = [
    ("extract", "Return only the ticket code in this sentence: The synthetic ticket code is DEMO42.", "DEMO42"),
    ("order", "Sort these numbers in ascending order: 7 3 2. Reply only with the numbers separated by single spaces.", "2 3 7"),
    ("logic", "For this synthetic fixture, all boxes are empty and X is a box. Is X empty? Reply with only YES or NO.", "YES"),
];

#[derive(Debug, Deserialize, Serialize)]
pub struct ModelBenchmarkResult {
    id: String,
    suite_version: String,
    config_version: i64,
    passed_cases: i32,
    cases: Vec<BenchmarkCaseResult>,
}

#[derive(Debug, Deserialize, Serialize)]
struct BenchmarkCaseResult {
    case_id: String,
    passed: bool,
    latency_ms: i64,
    total_tokens: Option<i64>,
    reason_code: Option<String>,
}

#[derive(sqlx::FromRow)]
struct ModelTarget {
    display_name: String,
    upstream_model_id: String,
    provider_type: String,
    base_url: String,
    api_key_encrypted: Option<String>,
    config_version: i64,
    provider_version: i64,
}

async fn run_case(
    llm: &dyn Llm,
    model: &str,
    (id, prompt, expected): (&str, &str, &str),
) -> BenchmarkCaseResult {
    let start = Instant::now();
    let request = LlmRequest::new(model, vec![Content::new("user").with_text(prompt)]).with_config(
        GenerateContentConfig {
            max_output_tokens: Some(64),
            ..Default::default()
        },
    );
    let result = tokio::time::timeout(Duration::from_secs(22), async {
        let mut responses = llm
            .generate_content(request, false)
            .await
            .map_err(|_| "UPSTREAM_ERROR")?;
        let mut text = String::new();
        let mut tokens = None;
        while let Some(response) = responses.next().await {
            let response = response.map_err(|_| "UPSTREAM_ERROR")?;
            if response.error_message.is_some() {
                return Err("UPSTREAM_ERROR");
            }
            if let Some(usage) = response.usage_metadata {
                tokens = Some(i64::from(usage.total_token_count.max(0)));
            }
            if response.partial {
                continue;
            }
            if let Some(content) = response.content {
                for part in content.parts.iter().filter_map(Part::text) {
                    if text.len().saturating_add(part.len()) > 512 {
                        return Err("OUTPUT_TOO_LONG");
                    }
                    text.push_str(part);
                }
            }
        }
        if text.trim().is_empty() {
            return Err("EMPTY_OUTPUT");
        }
        let scorer = ResponseScorer::with_config(ResponseMatchConfig {
            algorithm: SimilarityAlgorithm::Exact,
            ..Default::default()
        });
        Ok((scorer.score(expected, text.trim()) == 1.0, tokens))
    })
    .await
    .unwrap_or(Err("UPSTREAM_TIMEOUT"));
    let (passed, total_tokens, reason_code) = match result {
        Ok((passed, tokens)) => (passed, tokens, (!passed).then_some("ANSWER_MISMATCH")),
        Err(code) => (false, None, Some(code)),
    };
    BenchmarkCaseResult {
        case_id: id.to_string(),
        passed,
        latency_ms: start.elapsed().as_millis() as i64,
        total_tokens,
        reason_code: reason_code.map(str::to_string),
    }
}

impl ModelManagementService {
    pub async fn run_model_benchmark(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
        project_id: &str,
        model_id: &str,
    ) -> Result<ModelBenchmarkResult, AppError> {
        let (tenant, user) = self.require_tenant_admin(actor, tenant_id).await?;
        let project = self.authz.authorize_project(actor, project_id).await?;
        if project.tenant_id != tenant {
            return Err(AppError::NotFound);
        }
        let project = project.project_id;
        let scope = TenantScope::with_project(tenant.clone(), project.clone());
        let target = self.benchmark_target(&scope, &user, model_id).await?;
        let key = target
            .api_key_encrypted
            .as_deref()
            .map(|value| self.cipher.decrypt(value))
            .transpose()?;
        let llm = build_adk_llm_for_provider(
            Some(&target.provider_type),
            &target.base_url,
            key.as_deref(),
            &target.upstream_model_id,
        )
        .map_err(|_| AppError::ServiceUnavailable("不能初始化当前模型配置".into()))?;

        let cases = join_all(
            CASES
                .into_iter()
                .map(|case| run_case(llm.as_ref(), &target.upstream_model_id, case)),
        )
        .await;
        let passed_cases = cases.iter().filter(|case| case.passed).count() as i32;
        let result = ModelBenchmarkResult {
            id: format!("eval_{}", ulid::Ulid::generate()),
            suite_version: SUITE_VERSION.into(),
            config_version: target.config_version,
            passed_cases,
            cases,
        };
        let model = model_id.to_string();
        let suite_id = format!("suite_{}", ulid::Ulid::generate());
        self.require_tenant_admin(actor, tenant_id).await?;
        run_in_tenant_tx(&self.pool, &scope, move |tx| Box::pin(async move {
            let fresh = fetch_model_target(tx, &tenant, &project, &user, &model).await?;
            if fresh.config_version != target.config_version || fresh.provider_version != target.provider_version {
                return Err(AppError::Conflict("评测期间模型或供应商配置已变更，请重试".into()));
            }
            sqlx::query("INSERT INTO eval_suites (id, tenant_id, project_id, owner_user_id, name, target_type, cases_json, pass_threshold)
                        VALUES ($1, $2, $3, $4, $5, 'model', $6, 1)")
                .bind(&suite_id).bind(&tenant).bind(&project).bind(&user).bind(SUITE_VERSION).bind(json!(CASES))
                .execute(&mut **tx).await?;
            let case_count = result.cases.len() as i32;
            let pass_rate = f64::from(passed_cases) / f64::from(case_count);
            let avg_ms = result.cases.iter().map(|case| case.latency_ms).sum::<i64>() / i64::from(case_count);
            let tokens = result.cases.iter().filter_map(|case| case.total_tokens).sum::<i64>();
            sqlx::query("INSERT INTO eval_runs (id, tenant_id, project_id, suite_id, owner_user_id,
                          target_model_id, target_label, judge_mode, status, total_cases, passed_cases,
                          pass_rate, avg_score, avg_latency_ms, total_tokens, results_json, completed_at)
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'completed', $9, $10, $11, $11, $12, $13, $14, NOW())")
                .bind(&result.id).bind(&tenant).bind(&project).bind(&suite_id).bind(&user)
                .bind(&model).bind(&target.display_name).bind(SUITE_VERSION).bind(case_count)
                .bind(passed_cases).bind(pass_rate).bind(avg_ms).bind(tokens).bind(json!([result]))
                .execute(&mut **tx).await?;
            Ok(result)
        })).await
    }

    pub async fn latest_model_benchmark(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
        project_id: &str,
        model_id: &str,
    ) -> Result<Option<ModelBenchmarkResult>, AppError> {
        let (tenant, user) = self.require_tenant_admin(actor, tenant_id).await?;
        let project = self.authz.authorize_project(actor, project_id).await?;
        if project.tenant_id != tenant {
            return Err(AppError::NotFound);
        }
        let project = project.project_id;
        let scope = TenantScope::with_project(tenant.clone(), project.clone());
        let model = model_id.to_string();
        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                fetch_model_target(tx, &tenant, &project, &user, &model).await?;
                let row: Option<Value> = sqlx::query_scalar(
                    "SELECT results_json->0 FROM eval_runs
                 WHERE tenant_id = $1 AND project_id = $2 AND owner_user_id = $3
                   AND target_model_id = $4 AND judge_mode = $5
                 ORDER BY created_at DESC, id DESC LIMIT 1",
                )
                .bind(tenant)
                .bind(project)
                .bind(user)
                .bind(model)
                .bind(SUITE_VERSION)
                .fetch_optional(&mut **tx)
                .await?;
                row.map(serde_json::from_value)
                    .transpose()
                    .map_err(|error| AppError::Internal(error.into()))
            })
        })
        .await
    }

    async fn benchmark_target(
        &self,
        scope: &TenantScope,
        user: &str,
        model: &str,
    ) -> Result<ModelTarget, AppError> {
        let tenant = scope.tenant_id.clone();
        let project = scope.project_id.clone().ok_or(AppError::NotFound)?;
        let user = user.to_string();
        let model = model.to_string();
        run_in_tenant_tx(&self.pool, scope, move |tx| {
            Box::pin(async move { fetch_model_target(tx, &tenant, &project, &user, &model).await })
        })
        .await
    }
}

async fn fetch_model_target(
    tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
    tenant: &str,
    project: &str,
    user: &str,
    model: &str,
) -> Result<ModelTarget, AppError> {
    sqlx::query_as(
        "SELECT m.display_name, m.upstream_model_id, p.provider_type, p.base_url,
                p.api_key_encrypted, m.config_version, p.config_version AS provider_version
         FROM llm_models m JOIN llm_provider_configs p ON (p.tenant_id,p.id) = (m.tenant_id,m.provider_id)
         WHERE m.tenant_id = $1 AND m.id = $2 AND public.auth_resolve_user_project_tenant($3, $4) = $1
           AND m.enabled AND m.verified_version = m.config_version AND p.enabled AND p.revoked_at IS NULL
           AND m.capabilities ? 'chat' AND (m.scope = 'tenant' OR (m.scope = 'projects' AND m.project_ids ? $4))",
    ).bind(tenant).bind(model).bind(user).bind(project).fetch_optional(&mut **tx)
     .await?.ok_or(AppError::NotFound)
}

#[cfg(test)]
mod tests {
    use super::*;
    use adk_rust::model::{ScriptedLlm, ScriptedResponse};

    #[tokio::test]
    async fn benchmark_distinguishes_wrong_order_from_correct_answer() {
        let llm = ScriptedLlm::new(
            "fixture",
            vec![
                ScriptedResponse::text("2 3 7"),
                ScriptedResponse::text("2 7 3"),
            ],
        );
        assert!(run_case(&llm, "fixture", CASES[1]).await.passed);
        let failed = run_case(&llm, "fixture", CASES[1]).await;
        assert!(!failed.passed);
        assert_eq!(failed.reason_code.as_deref(), Some("ANSWER_MISMATCH"));
    }
}
