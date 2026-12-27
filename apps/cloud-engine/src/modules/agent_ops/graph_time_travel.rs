use std::{collections::BTreeMap, sync::Arc};

use adk_rust::graph::{
    ExecutionConfig, GraphAgent, MemoryCheckpointer, NodeOutput, State, END, START,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// 只包含已持久化的运行边界摘要；不包含原始会话状态或可执行动作。
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct GraphCheckpointRecord {
    pub step_index: i32,
    pub node_name: String,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct TimeTravelForkResult {
    pub graph_thread_id: String,
    pub forked_thread_id: String,
    pub from_step: i32,
    pub recorded_events_count: usize,
    pub applied_guidance: Option<String>,
    pub state_digest: String,
}

/// 把持久化的边界投影装入 ADK Graph，再建立只读分支。这里没有工具节点或设备节点。
pub async fn replay_and_fork_via_adk_graph(
    parent_run_id: &str,
    forked_run_id: &str,
    from_step: i32,
    checkpoint_snapshot: &Value,
    guidance_hint: Option<&str>,
) -> Result<TimeTravelForkResult, String> {
    let checkpointer = Arc::new(MemoryCheckpointer::new());
    let snap_clone = checkpoint_snapshot.clone();
    let guidance_owned = guidance_hint.map(str::to_string);

    let graph = GraphAgent::builder("workbench_time_travel_graph")
        .description("AI Workbench AgentOps 有状态图检查点重放与时间旅行分叉节点")
        .channels(&["snapshot", "guidance", "fork_meta"])
        .node_fn("restore_checkpoint", move |_ctx| {
            let snap = snap_clone.clone();
            async move { Ok(NodeOutput::new().with_update("snapshot", snap)) }
        })
        .node_fn("apply_fork_branch", move |ctx| {
            let guide = guidance_owned.clone();
            async move {
                let events_len = ctx
                    .get("snapshot")
                    .and_then(|s| s.get("adk_event_count"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let meta = json!({
                    "from_step": from_step,
                    "recorded_events_count": events_len,
                    "has_guidance": guide.is_some(),
                    "engine": "adk-graph-3.1::time-travel"
                });
                let mut out = NodeOutput::new().with_update("fork_meta", meta);
                if let Some(g) = guide {
                    out = out.with_update("guidance", json!(g));
                }
                Ok(out)
            }
        })
        .edge(START, "restore_checkpoint")
        .edge("restore_checkpoint", "apply_fork_branch")
        .edge("apply_fork_branch", END)
        .checkpointer_arc(checkpointer)
        .build()
        .map_err(|e| format!("构建 adk-graph 时间旅行状态图失败：{e}"))?;

    let parent_thread = format!("thread_{parent_run_id}");
    let fork_thread = format!("thread_{forked_run_id}_step_{from_step}");

    graph
        .invoke(State::new(), ExecutionConfig::new(&parent_thread))
        .await
        .map_err(|e| format!("执行 adk-graph 检查点重放失败：{e}"))?;
    let history = graph
        .graph()
        .time_travel(&parent_thread)
        .map_err(|e| e.to_string())?;
    let last = history
        .steps()
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|step| step.step)
        .max()
        .ok_or("ADK Graph 未保存检查点")?;
    history
        .fork_at(last, &fork_thread)
        .await
        .map_err(|e| e.to_string())?;
    let final_state = graph
        .graph()
        .get_state(&fork_thread)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("ADK Graph 未保存分叉检查点")?;

    let recorded_events_count = final_state
        .get("fork_meta")
        .and_then(|m| m.get("recorded_events_count"))
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;

    let canonical_state: BTreeMap<_, _> = final_state.into_iter().collect();
    let serialized = serde_json::to_string(&canonical_state).map_err(|error| error.to_string())?;
    let digest = crate::modules::identity::domain::sha256_hex(&serialized);

    Ok(TimeTravelForkResult {
        graph_thread_id: parent_thread,
        forked_thread_id: fork_thread,
        from_step,
        recorded_events_count,
        applied_guidance: guidance_hint.map(str::to_string),
        state_digest: digest.chars().take(16).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn replays_checkpoint_snapshot_with_adk_graph() {
        let snap = json!({
            "step_count": 2,
            "adk_event_count": 2
        });
        let res = replay_and_fork_via_adk_graph(
            "arun_parent_1",
            "arun_fork_1",
            2,
            &snap,
            Some("改用只读接口核对状态"),
        )
        .await
        .expect("graph replay ok");
        assert_eq!(res.from_step, 2);
        assert_eq!(res.recorded_events_count, 2);
        assert_eq!(
            res.applied_guidance.as_deref(),
            Some("改用只读接口核对状态")
        );
        assert_eq!(res.state_digest.len(), 16);
        let again = replay_and_fork_via_adk_graph(
            "arun_parent_1",
            "arun_fork_2",
            2,
            &snap,
            Some("改用只读接口核对状态"),
        )
        .await
        .expect("repeat preview");
        assert_ne!(res.forked_thread_id, again.forked_thread_id);
        assert_eq!(res.state_digest, again.state_digest);
    }
}
