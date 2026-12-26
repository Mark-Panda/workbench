use std::fmt;
use std::net::SocketAddr;

use anyhow::{bail, Context, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectorMode {
    /// 凭据配置完整时启用真实连接器；仅本地缺凭据时回退契约桩（不适用于单次请求级降级）。
    Auto,
    /// 强制真实连接器：缺凭据启动报错，运行期故障返回 503/待对账，绝不回退到契约桩。
    Live,
    /// 显式离线契约桩（仅用于本地确定性测试与无网验收）。
    Stub,
}

impl ConnectorMode {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Ok(Self::Auto),
            "live" => Ok(Self::Live),
            "stub" => Ok(Self::Stub),
            other => bail!("invalid connector mode '{other}' (expected auto|live|stub)"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct FeishuLiveConfig {
    pub api_base: String,
    pub app_id: String,
    pub app_secret: String,
    pub mindnote_template_token: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LlmLiveConfig {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
}

#[derive(Clone)]
pub struct AppConfig {
    pub database_url: String,
    pub database_admin_url: String,
    pub redis_url: String,
    pub s3_endpoint: String,
    pub s3_region: String,
    pub s3_bucket: String,
    pub s3_access_key: String,
    pub s3_secret_key: String,
    pub api_bind_addr: SocketAddr,
    pub tunnel_bind_addr: SocketAddr,
    pub tunnel_internal_url: String,
    pub jwt_secret: String,
    pub cursor_hmac_secret: String,
    pub access_token_ttl_seconds: i64,
    pub refresh_token_ttl_seconds: i64,
    pub cookie_secure: bool,
    pub feishu_connector_mode: ConnectorMode,
    pub feishu_api_base: String,
    pub feishu_app_id: Option<String>,
    pub feishu_app_secret: Option<String>,
    pub feishu_pilot_base_app_token: Option<String>,
    pub feishu_pilot_base_table_id: Option<String>,
    pub feishu_mindnote_template_token: Option<String>,
    pub llm_connector_mode: ConnectorMode,
    pub llm_url: Option<String>,
    pub llm_api_key: Option<String>,
    pub llm_model: Option<String>,
}

/// 严禁在 Debug 输出中泄露任何数据库连接串、签名密钥、飞书 App Secret 或模型 API Key。
impl fmt::Debug for AppConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppConfig")
            .field("database_url", &"[REDACTED]")
            .field("database_admin_url", &"[REDACTED]")
            .field("redis_url", &self.redis_url)
            .field("s3_endpoint", &self.s3_endpoint)
            .field("s3_region", &self.s3_region)
            .field("s3_bucket", &self.s3_bucket)
            .field("s3_access_key", &"[REDACTED]")
            .field("s3_secret_key", &"[REDACTED]")
            .field("api_bind_addr", &self.api_bind_addr)
            .field("tunnel_bind_addr", &self.tunnel_bind_addr)
            .field("tunnel_internal_url", &self.tunnel_internal_url)
            .field("jwt_secret", &"[REDACTED]")
            .field("cursor_hmac_secret", &"[REDACTED]")
            .field("access_token_ttl_seconds", &self.access_token_ttl_seconds)
            .field("refresh_token_ttl_seconds", &self.refresh_token_ttl_seconds)
            .field("cookie_secure", &self.cookie_secure)
            .field("feishu_connector_mode", &self.feishu_connector_mode)
            .field("feishu_api_base", &self.feishu_api_base)
            .field("feishu_app_id_configured", &self.feishu_app_id.is_some())
            .field(
                "feishu_app_secret_configured",
                &self.feishu_app_secret.is_some(),
            )
            .field("llm_connector_mode", &self.llm_connector_mode)
            .field("llm_url", &self.llm_url)
            .field("llm_api_key_configured", &self.llm_api_key.is_some())
            .field("llm_model", &self.llm_model)
            .finish()
    }
}

impl AppConfig {
    pub fn from_env() -> Result<Self> {
        let _ = dotenvy::dotenv();

        let database_url = env_or_default(
            "DATABASE_URL",
            "postgres://workbench_app:dev_app_change_me@127.0.0.1:5433/ai_workbench",
        );
        let database_admin_url = env_or_default(
            "DATABASE_ADMIN_URL",
            "postgres://workbench_admin:dev_admin_change_me@127.0.0.1:5433/ai_workbench",
        );
        let redis_url = env_or_default("REDIS_URL", "redis://127.0.0.1:6380");
        let s3_endpoint = env_or_default("S3_ENDPOINT", "http://127.0.0.1:9000");
        let s3_region = env_or_default("S3_REGION", "us-east-1");
        let s3_bucket = env_or_default("S3_BUCKET", "ai-workbench-dev");
        let s3_access_key = env_or_default("S3_ACCESS_KEY", "workbench_minio_dev");
        let s3_secret_key = env_or_default("S3_SECRET_KEY", "dev_minio_change_me");

        let api_bind_addr: SocketAddr = env_or_default("API_BIND_ADDR", "127.0.0.1:18080")
            .parse()
            .context("invalid API_BIND_ADDR")?;
        let tunnel_bind_addr: SocketAddr = env_or_default("TUNNEL_BIND_ADDR", "127.0.0.1:18081")
            .parse()
            .context("invalid TUNNEL_BIND_ADDR")?;
        let tunnel_internal_url = env_or_default("TUNNEL_INTERNAL_URL", "http://127.0.0.1:18081");

        let jwt_secret = env_or_default(
            "JWT_SECRET",
            "dev-only-jwt-secret-replace-in-real-env-32bytes",
        );
        let cursor_hmac_secret = env_or_default(
            "CURSOR_HMAC_SECRET",
            "dev-only-cursor-secret-replace-in-real-env-32bytes",
        );

        let access_token_ttl_seconds = env_or_default("ACCESS_TOKEN_TTL_SECONDS", "900")
            .parse()
            .context("invalid ACCESS_TOKEN_TTL_SECONDS")?;
        let refresh_token_ttl_seconds = env_or_default("REFRESH_TOKEN_TTL_SECONDS", "604800")
            .parse()
            .context("invalid REFRESH_TOKEN_TTL_SECONDS")?;
        let cookie_secure = env_or_default("COOKIE_SECURE", "false")
            .parse()
            .context("invalid COOKIE_SECURE")?;

        let feishu_connector_mode =
            ConnectorMode::parse(&env_or_default("FEISHU_CONNECTOR_MODE", "auto"))?;
        let feishu_api_base = env_or_default("FEISHU_API_BASE", "https://open.feishu.cn");
        let feishu_app_id = env_opt("FEISHU_APP_ID");
        let feishu_app_secret = env_opt("FEISHU_APP_SECRET");
        let feishu_pilot_base_app_token = env_opt("FEISHU_PILOT_BASE_APP_TOKEN");
        let feishu_pilot_base_table_id = env_opt("FEISHU_PILOT_BASE_TABLE_ID");
        let feishu_mindnote_template_token = env_opt("FEISHU_MINDNOTE_TEMPLATE_TOKEN");

        let llm_connector_mode =
            ConnectorMode::parse(&env_or_default("LLM_CONNECTOR_MODE", "auto"))?;
        let llm_url = env_opt("LLM_URL");
        let llm_api_key = env_opt("LLM_API_KEY");
        let llm_model = env_opt("LLM_MODEL");

        let cfg = Self {
            database_url,
            database_admin_url,
            redis_url,
            s3_endpoint,
            s3_region,
            s3_bucket,
            s3_access_key,
            s3_secret_key,
            api_bind_addr,
            tunnel_bind_addr,
            tunnel_internal_url,
            jwt_secret,
            cursor_hmac_secret,
            access_token_ttl_seconds,
            refresh_token_ttl_seconds,
            cookie_secure,
            feishu_connector_mode,
            feishu_api_base,
            feishu_app_id,
            feishu_app_secret,
            feishu_pilot_base_app_token,
            feishu_pilot_base_table_id,
            feishu_mindnote_template_token,
            llm_connector_mode,
            llm_url,
            llm_api_key,
            llm_model,
        };

        // 若显式要求 live 模式，则在启动时强制校验凭据完整，杜绝静默降级回 stub
        let _ = cfg.resolve_feishu_live()?;
        let _ = cfg.resolve_llm_live()?;

        Ok(cfg)
    }

    pub fn internal_gateway_secret(&self) -> String {
        if let Some(explicit) = env_opt("INTERNAL_GATEWAY_SECRET") {
            return explicit;
        }
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(b"internal-tunnel-bridge:");
        h.update(self.jwt_secret.as_bytes());
        hex::encode(h.finalize())
    }

    pub fn resolve_feishu_live(&self) -> Result<Option<FeishuLiveConfig>> {
        match self.feishu_connector_mode {
            ConnectorMode::Stub => Ok(None),
            ConnectorMode::Live => match (&self.feishu_app_id, &self.feishu_app_secret) {
                (Some(app_id), Some(app_secret)) => Ok(Some(FeishuLiveConfig {
                    api_base: self.feishu_api_base.clone(),
                    app_id: app_id.clone(),
                    app_secret: app_secret.clone(),
                    mindnote_template_token: self.feishu_mindnote_template_token.clone(),
                })),
                _ => bail!(
                    "FEISHU_CONNECTOR_MODE=live requires both FEISHU_APP_ID and FEISHU_APP_SECRET"
                ),
            },
            ConnectorMode::Auto => match (&self.feishu_app_id, &self.feishu_app_secret) {
                (Some(app_id), Some(app_secret)) => Ok(Some(FeishuLiveConfig {
                    api_base: self.feishu_api_base.clone(),
                    app_id: app_id.clone(),
                    app_secret: app_secret.clone(),
                    mindnote_template_token: self.feishu_mindnote_template_token.clone(),
                })),
                _ => Ok(None),
            },
        }
    }

    pub fn resolve_llm_live(&self) -> Result<Option<LlmLiveConfig>> {
        match self.llm_connector_mode {
            ConnectorMode::Stub => Ok(None),
            ConnectorMode::Live => match (&self.llm_url, &self.llm_api_key, &self.llm_model) {
                (Some(base_url), Some(api_key), Some(model)) => Ok(Some(LlmLiveConfig {
                    base_url: base_url.clone(),
                    api_key: api_key.clone(),
                    model: model.clone(),
                })),
                _ => bail!("LLM_CONNECTOR_MODE=live requires LLM_URL, LLM_API_KEY, and LLM_MODEL"),
            },
            ConnectorMode::Auto => match (&self.llm_url, &self.llm_api_key, &self.llm_model) {
                (Some(base_url), Some(api_key), Some(model)) => Ok(Some(LlmLiveConfig {
                    base_url: base_url.clone(),
                    api_key: api_key.clone(),
                    model: model.clone(),
                })),
                _ => Ok(None),
            },
        }
    }
}

fn env_or_default(key: &str, default: &str) -> String {
    std::env::var(key)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn env_opt(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}
