use std::sync::RwLock;

use chrono::{DateTime, Duration, Utc};

/// 可注入时钟抽象（生产默认 `SystemClock`，自动化验证 AC-06 注入 `ManualClock` 推进排队/总截止/收尾窗口）。
pub trait Clock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

#[derive(Debug)]
pub struct ManualClock {
    current: RwLock<DateTime<Utc>>,
}

impl ManualClock {
    pub fn new(start: DateTime<Utc>) -> Self {
        Self {
            current: RwLock::new(start),
        }
    }

    pub fn advance(&self, delta: Duration) -> DateTime<Utc> {
        let mut guard = self.current.write().expect("manual clock lock poisoned");
        *guard += delta;
        *guard
    }

    pub fn set(&self, ts: DateTime<Utc>) {
        let mut guard = self.current.write().expect("manual clock lock poisoned");
        *guard = ts;
    }
}

impl Clock for ManualClock {
    fn now(&self) -> DateTime<Utc> {
        *self.current.read().expect("manual clock lock poisoned")
    }
}
