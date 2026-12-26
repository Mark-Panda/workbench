use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use tracing::info;

#[derive(Debug, Clone)]
pub struct MailEnvelope {
    pub to: String,
    pub kind: MailKind,
    pub subject: String,
    pub challenge_id: String,
    /// 仅供本地测试投递器在内存中捕获校验码，严禁写入生产日志或 HTTP 错误体。
    pub proof: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailKind {
    VerifyEmail,
    TenantInvitation,
}

#[async_trait]
pub trait MailDelivery: Send + Sync {
    async fn send(&self, msg: MailEnvelope) -> anyhow::Result<()>;
    fn captured_messages(&self) -> Vec<MailEnvelope> {
        Vec::new()
    }
}

/// 内存测试投递器（P0-02 本地与集成测试用，服务端执行真实邮箱验证与邀请逻辑）。
#[derive(Default, Clone)]
pub struct InMemoryMailDelivery {
    messages: Arc<Mutex<Vec<MailEnvelope>>>,
}

impl InMemoryMailDelivery {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn messages(&self) -> Vec<MailEnvelope> {
        self.messages
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

#[async_trait]
impl MailDelivery for InMemoryMailDelivery {
    async fn send(&self, msg: MailEnvelope) -> anyhow::Result<()> {
        let domain = msg.to.split('@').nth(1).unwrap_or("unknown");
        info!(
            mail_kind = ?msg.kind,
            recipient_domain = domain,
            challenge_id = %msg.challenge_id,
            "captured email in local test mail delivery"
        );
        if let Ok(mut guard) = self.messages.lock() {
            guard.push(msg);
        }
        Ok(())
    }

    fn captured_messages(&self) -> Vec<MailEnvelope> {
        self.messages()
    }
}
