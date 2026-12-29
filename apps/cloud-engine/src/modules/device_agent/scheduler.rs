use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

pub const COOLING_TEMPERATURE_C: f32 = 43.5;
pub const LOW_BATTERY_PERCENT: i32 = 15;
pub const RESUME_TEMPERATURE_C: f32 = 37.0;
pub const RESUME_BATTERY_PERCENT: i32 = 50;
pub const DEFAULT_PRIORITY: u8 = 5;
pub const MAX_PRIORITY: u8 = 9;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceSkipReason {
    Offline,
    Busy,
    Cooling,
    TemperatureTooHigh,
    BatteryTooLow,
    PlatformMismatch,
}

impl DeviceSkipReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Offline => "offline",
            Self::Busy => "busy",
            Self::Cooling => "cooling",
            Self::TemperatureTooHigh => "temperature_too_high",
            Self::BatteryTooLow => "battery_too_low",
            Self::PlatformMismatch => "platform_mismatch",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScheduleDevice {
    pub device_id: String,
    pub platform: String,
    pub app_version: Option<String>,
    pub online: bool,
    pub busy: bool,
    pub temperature_celsius: Option<f32>,
    pub battery_percent: Option<i32>,
    pub cooldown_until: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct ScheduleCase {
    pub case_id: String,
    pub platform: String,
    pub priority: u8,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ScheduleAssignment {
    pub case_id: String,
    pub device_id: String,
    pub priority: u8,
}

#[derive(Debug, Clone, Serialize)]
pub struct UnassignedCase {
    pub case_id: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SchedulePlan {
    pub assignments: Vec<ScheduleAssignment>,
    pub unassigned: Vec<UnassignedCase>,
}

/// 判断设备是否因温度过高/电量过低进入降温充电冷却，以及冷却是否已完成。
pub fn cooldown_state(
    temperature_celsius: Option<f32>,
    battery_percent: Option<i32>,
    cooldown_until: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> (bool, Option<DateTime<Utc>>) {
    let too_hot = temperature_celsius.is_some_and(|t| t >= COOLING_TEMPERATURE_C);
    let low_battery = battery_percent.is_some_and(|b| b < LOW_BATTERY_PERCENT);
    if too_hot || low_battery {
        return (true, Some(now + Duration::minutes(30)));
    }
    if let Some(until) = cooldown_until {
        if until > now {
            return (true, Some(until));
        }
        let recovered = temperature_celsius.is_none_or(|t| t < RESUME_TEMPERATURE_C)
            && battery_percent.is_none_or(|b| b > RESUME_BATTERY_PERCENT);
        if !recovered {
            return (true, Some(now + Duration::minutes(5)));
        }
    }
    (false, None)
}

pub fn skip_reason(
    device: &ScheduleDevice,
    case_platform: &str,
    now: DateTime<Utc>,
) -> Option<DeviceSkipReason> {
    if !device.online {
        return Some(DeviceSkipReason::Offline);
    }
    if device.busy {
        return Some(DeviceSkipReason::Busy);
    }
    if !device.platform.eq_ignore_ascii_case(case_platform) {
        return Some(DeviceSkipReason::PlatformMismatch);
    }
    let (cooling, _) = cooldown_state(
        device.temperature_celsius,
        device.battery_percent,
        device.cooldown_until,
        now,
    );
    if cooling {
        if device
            .temperature_celsius
            .is_some_and(|t| t >= COOLING_TEMPERATURE_C)
        {
            return Some(DeviceSkipReason::TemperatureTooHigh);
        }
        if device
            .battery_percent
            .is_some_and(|b| b < LOW_BATTERY_PERCENT)
        {
            return Some(DeviceSkipReason::BatteryTooLow);
        }
        return Some(DeviceSkipReason::Cooling);
    }
    None
}

fn device_score(device: &ScheduleDevice, app_version: Option<&str>) -> (i64, i64, i64) {
    let version_affinity = match (app_version, device.app_version.as_deref()) {
        (Some(required), Some(actual)) if required == actual => 0,
        _ => 1,
    };
    let temperature = device
        .temperature_celsius
        .map(|t| (t * 10.0) as i64)
        .unwrap_or(0);
    let battery = device.battery_percent.unwrap_or(100) as i64;
    (version_affinity, temperature, -battery)
}

/// 按优先级（高优先先排）、平台亲和、应用版本亲和与设备健康度规划批量任务分配。
/// 每个设备一次只分配一个运行；平台不匹配、离线、占用、温度过高、电量过低均给出原因。
pub fn plan_assignments(
    cases: &[ScheduleCase],
    devices: &[ScheduleDevice],
    required_app_version: Option<&str>,
    now: DateTime<Utc>,
) -> SchedulePlan {
    let mut ordered: Vec<&ScheduleCase> = cases.iter().collect();
    ordered.sort_by(|a, b| {
        b.priority
            .cmp(&a.priority)
            .then_with(|| a.case_id.cmp(&b.case_id))
    });

    let mut used_devices: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut assignments = Vec::new();
    let mut unassigned = Vec::new();

    for case in ordered {
        let mut best: Option<(&ScheduleDevice, (i64, i64, i64))> = None;
        let mut reasons: Vec<DeviceSkipReason> = Vec::new();
        for device in devices {
            if used_devices.contains(device.device_id.as_str()) {
                reasons.push(DeviceSkipReason::Busy);
                continue;
            }
            if let Some(reason) = skip_reason(device, &case.platform, now) {
                reasons.push(reason);
                continue;
            }
            let score = device_score(device, required_app_version);
            if best.is_none_or(|(_, best_score)| score < best_score) {
                best = Some((device, score));
            }
        }
        match best {
            Some((device, _)) => {
                used_devices.insert(device.device_id.as_str());
                assignments.push(ScheduleAssignment {
                    case_id: case.case_id.clone(),
                    device_id: device.device_id.clone(),
                    priority: case.priority,
                });
            }
            None => {
                let reason = dominant_reason(&reasons);
                unassigned.push(UnassignedCase {
                    case_id: case.case_id.clone(),
                    reason,
                });
            }
        }
    }

    SchedulePlan {
        assignments,
        unassigned,
    }
}

fn dominant_reason(reasons: &[DeviceSkipReason]) -> String {
    if reasons.is_empty() {
        return "no_devices".to_string();
    }
    if !reasons
        .iter()
        .all(|reason| *reason == DeviceSkipReason::PlatformMismatch)
    {
        for candidate in [
            DeviceSkipReason::TemperatureTooHigh,
            DeviceSkipReason::BatteryTooLow,
            DeviceSkipReason::Cooling,
            DeviceSkipReason::Busy,
            DeviceSkipReason::Offline,
            DeviceSkipReason::PlatformMismatch,
        ] {
            if reasons.contains(&candidate) {
                return candidate.as_str().to_string();
            }
        }
    }
    DeviceSkipReason::PlatformMismatch.as_str().to_string()
}

#[derive(Debug, Clone, Deserialize)]
pub struct SchedulePreviewRequest {
    pub case_ids: Vec<String>,
    #[serde(default)]
    pub priorities: std::collections::HashMap<String, u8>,
    #[serde(default)]
    pub required_app_version: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 28, 8, 0, 0).unwrap()
    }

    fn device(id: &str, platform: &str) -> ScheduleDevice {
        ScheduleDevice {
            device_id: id.to_string(),
            platform: platform.to_string(),
            app_version: None,
            online: true,
            busy: false,
            temperature_celsius: Some(30.0),
            battery_percent: Some(80),
            cooldown_until: None,
        }
    }

    #[test]
    fn priority_wins_and_high_priority_case_gets_best_device() {
        let devices = vec![device("d1", "android"), device("d2", "android")];
        let cases = vec![
            ScheduleCase {
                case_id: "low".to_string(),
                platform: "android".to_string(),
                priority: 1,
            },
            ScheduleCase {
                case_id: "high".to_string(),
                platform: "android".to_string(),
                priority: 9,
            },
        ];
        let plan = plan_assignments(&cases, &devices, None, now());
        assert_eq!(plan.assignments[0].case_id, "high");
        assert_eq!(plan.assignments[1].case_id, "low");
    }

    #[test]
    fn hot_or_low_battery_devices_are_skipped_with_reason() {
        let mut hot = device("hot", "android");
        hot.temperature_celsius = Some(44.0);
        let mut low = device("low", "android");
        low.battery_percent = Some(10);
        let cases = vec![ScheduleCase {
            case_id: "c1".to_string(),
            platform: "android".to_string(),
            priority: 5,
        }];
        let plan = plan_assignments(&cases, &[hot, low], None, now());
        assert!(plan.assignments.is_empty());
        assert_eq!(plan.unassigned[0].reason, "temperature_too_high");

        let cooling = ScheduleDevice {
            cooldown_until: Some(now() + Duration::minutes(10)),
            temperature_celsius: Some(40.0),
            battery_percent: Some(60),
            ..device("cool", "android")
        };
        let plan = plan_assignments(&cases, &[cooling], None, now());
        assert_eq!(plan.unassigned[0].reason, "cooling");
    }

    #[test]
    fn platform_mismatch_and_app_version_affinity() {
        let ios = device("ios-1", "ios");
        let older = device("and-old", "android");
        let mut newer = device("and-new", "android");
        newer.app_version = Some("3.2.1".to_string());
        let cases = vec![ScheduleCase {
            case_id: "c1".to_string(),
            platform: "android".to_string(),
            priority: 5,
        }];
        let plan = plan_assignments(&cases, &[ios, older, newer], Some("3.2.1"), now());
        assert_eq!(plan.assignments[0].device_id, "and-new");

        let mismatch = plan_assignments(
            &[ScheduleCase {
                case_id: "c2".to_string(),
                platform: "harmony".to_string(),
                priority: 5,
            }],
            &[device("ios-2", "ios")],
            None,
            now(),
        );
        assert_eq!(mismatch.unassigned[0].reason, "platform_mismatch");
    }

    #[test]
    fn cooldown_recovers_only_after_temperature_and_battery_recover() {
        let t = now();
        let (cooling, until) = cooldown_state(Some(45.0), Some(90), None, t);
        assert!(cooling);
        assert_eq!(until, Some(t + Duration::minutes(30)));

        let still_hot = cooldown_state(Some(39.0), Some(80), Some(t - Duration::minutes(1)), t);
        assert!(still_hot.0);

        let recovered = cooldown_state(Some(36.0), Some(60), Some(t - Duration::minutes(1)), t);
        assert!(!recovered.0);
    }
}
