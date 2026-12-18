//! Item 4-51 stage 3: one delegated project job, followed by an independent review.

use super::*;

const REVIEW_MARKER: &str = "<<LABDESK-DELEGATE-REVIEW>>";

pub(crate) fn tool() -> Value {
    json!({
        "name": "delegate_work",
        "description": "Hand work to a separate worker agent, then have a reviewer check the report and file changes. Returns at once; the result comes later as a labdesk message in this session. The worker works in this session's project folder and has no person to ask, so include the goal, files, done criteria and how to check. Use it for large, well-defined work; do small edits and planning yourself; never call it from a subagent or while answering a labdesk message.",
        "inputSchema": {
            "type": "object",
            "properties": { "task": { "type": "string", "description": "The task, including goal, files, done criteria and checks (at most 8000 bytes)." } },
            "required": ["task"]
        }
    })
}

pub(crate) async fn call(state: &Arc<AppState>, s: &Arc<Session>, args: &Value) -> Result<String, String> {
    goal::chat::check_user(state, s).await?;
    start(state, s, args.get("task").and_then(Value::as_str).unwrap_or("")).await
}

/// It returns while the independent job runs.
pub(crate) async fn start(state: &Arc<AppState>, s: &Arc<Session>, task: &str) -> Result<String, String> {
    if task.trim().is_empty() || task.len() > 8000 {
        return Err("맡길 일을 1~8000바이트로 적어 주세요".into());
    }
    if s.read_only {
        return Err("가져온 기록에서는 일을 맡길 수 없습니다".into());
    }
    let session_model = state.store.get_session(&s.id).await.map_err(|e| format!("세션을 읽지 못했습니다: {e}"))?
        .and_then(|r| r.model).or_else(|| state.default_model_for(s.agent.name()));
    let (worker, agent) = state.roster_worker_model().into_iter().chain(session_model.clone())
        .find_map(|m| state.worker_harness(&m).map(|agent| (m, agent)))
        .ok_or("일을 맡을 하네스가 없습니다")?;
    let harness = agent_label(agent);
    let id = format!("dlg-{}", random_token());
    let (tx, rx) = watch::channel(false);
    {
        // Item 4-51: the dispatcher cannot take a message while the job claims the session.
        let _queue = s.queue.lock().await;
        let mut slot = s.delegate_cancel.lock().unwrap();
        if s.delegating.load(Ordering::SeqCst) {
            return Err("이미 맡긴 일이 진행 중입니다".into());
        }
        if goal::load(s).is_some_and(|g| g.active()) {
            return Err("목표 순환이 진행 중입니다. 끝난 뒤 일을 맡기세요".into());
        }
        *slot = Some(tx);
        s.delegating.store(true, Ordering::SeqCst);
    }
    let task_short = clip(task, 500);
    if let Err(e) = state.store_event(s, "delegate", None, json!({
        "id": id, "state": "running", "task": task_short, "worker": worker, "harness": harness,
    })).await {
        release(s);
        s.queue_notify.notify_one();
        state.broadcast_status(s).await;
        return Err(format!("맡긴 일을 기록하지 못했습니다: {e}"));
    }
    state.broadcast_status(s).await;
    let reply = format!("일하는 친구({worker})에게 맡겼습니다. 끝나면 결과와 검토를 labdesk 메시지로 보냅니다. 그동안 이 세션의 새 메시지는 기다립니다.");
    let (state, s, task) = (state.clone(), s.clone(), task.to_owned());
    tokio::spawn(async move {
        job(&state, &s, &id, &task, &worker, agent, session_model, rx).await;
    });
    Ok(reply)
}

pub(crate) fn cancel(s: &Session) {
    if let Some(tx) = s.delegate_cancel.lock().unwrap().as_ref() {
        tx.send_replace(true);
    }
}

fn release(s: &Session) {
    let mut slot = s.delegate_cancel.lock().unwrap();
    *slot = None;
    s.delegating.store(false, Ordering::SeqCst);
}

#[allow(clippy::too_many_arguments)]
async fn job(state: &Arc<AppState>, s: &Arc<Session>, id: &str, task: &str, worker: &str, agent: AgentKind, session_model: Option<String>, cancel: watch::Receiver<bool>) {
    let harness = agent_label(agent);
    let before = files_before_turn(state, s, id).await;
    let prompt = format!("{task}\n\n규칙:\n이 프로젝트 폴더 안에서만 일하세요.\n사용자에게 질문하지 마세요. 답할 사람이 없습니다.\n끝에는 짧게 보고하세요: 바꾼 것(파일), 확인한 방법(명령과 결과), 끝내지 못한 것.");
    let result = if *cancel.borrow() {
        Err(anyhow!("맡긴 일을 중지했습니다"))
    } else {
        run_worker(state, s, &s.cwd, Some(worker), &prompt, WorkerRun {
            rules: WorkerRules::Project(agent), cancel: cancel.clone(), cost_kind: "delegate-worker",
            limit: std::time::Duration::from_secs(120 * 60),
        }).await
    };
    // Item 4-51: cancelled and failed workers still get the same restore card.
    let changes = match files_after_turn(state, s, id, before).await {
        Some(handle) => match handle.await {
            Ok(v) => v,
            Err(e) => Some(json!({ "error": format!("파일 기록 작업이 멈췄습니다: {e}") })),
        },
        None => None,
    };
    let files = changes.as_ref().and_then(|v| v["total"].as_u64()).unwrap_or(0);
    let mut report = String::new();
    let mut error = None;
    let mut review = json!({ "reviewer": null, "verdict": "unknown", "why": "검토하지 못했습니다", "points": [] });
    match result {
        Ok(text) => {
            report = text;
            if !*cancel.borrow() {
                match review_job(state, s, task, worker, session_model, &report, changes.as_ref(), cancel.clone()).await {
                    Ok(v) => review = v,
                    Err(e) => error = Some(e),
                }
            }
        }
        Err(e) => error = Some(format!("{e:#}")),
    }
    // Item 4-51: close cancellation before publishing the final result.
    let cancelled = {
        let mut slot = s.delegate_cancel.lock().unwrap();
        let stopped = *cancel.borrow();
        *slot = None;
        stopped
    };
    let status = if cancelled { "cancelled" } else if error.is_some() { "failed" } else { "done" };
    let task_short = clip(task, 500);
    let report = clip(&report, 4000);
    let mut body = json!({ "id": id, "state": status, "task": task_short, "worker": worker, "harness": harness });
    for key in ["reviewer", "verdict", "why", "points"] {
        body[key] = review[key].clone();
    }
    body["report"] = json!(report);
    body["files"] = json!(files);
    if let Some(e) = &error { body["error"] = json!(e); }
    if let Err(e) = state.store_event(s, "delegate", None, body).await {
        tracing::warn!("delegate {id}: final event not saved: {e:#}");
    }
    if !cancelled {
        let result = match error {
            Some(e) => format!("오류: {e}\n일꾼 보고:\n{report}"),
            None => format!("일꾼 보고:\n{report}\n검토: {}\n이유: {}\n고칠 점:\n{}", review["verdict"].as_str().unwrap_or("unknown"), review["why"].as_str().unwrap_or(""),
                review["points"].as_array().into_iter().flatten().filter_map(Value::as_str).map(|p| format!("- {p}")).collect::<Vec<_>>().join("\n")),
        };
        let text = format!("🛠 [labdesk 일 맡기기 결과]\n맡긴 일: {task_short}\n{result}\n\n사용자에게 짧게 보고하세요. 검토가 fix이면 무엇을 고칠지 말하고, 직접 고치거나 다시 맡기기 전에 사용자에게 물어보세요.");
        if let Err(e) = enqueue_message_at(state, s, id, &text, true).await {
            tracing::warn!("delegate {id}: result not queued: {e:#}");
        }
    }
    // Item 4-51: the result must be queued before the dispatcher can take held messages.
    release(s);
    s.queue_notify.notify_one();
    state.broadcast_status(s).await;
    restart_if_idle(state).await;
}

#[allow(clippy::too_many_arguments)]
async fn review_job(state: &Arc<AppState>, s: &Arc<Session>, task: &str, worker: &str, session_model: Option<String>, report: &str, changes: Option<&Value>, cancel: watch::Receiver<bool>) -> Result<Value, String> {
    let mut evidence = String::new();
    if let Some(changes) = changes.filter(|v| v.get("error").is_none()) {
        let mut files: Vec<&str> = changes["files"].as_array().into_iter().flatten().filter_map(|v| v["path"].as_str()).collect();
        evidence.push_str(&format!("바뀐 파일 (총 {}개):\n{}\n", changes["total"], files.join("\n")));
        if changes["overlapped"] == true { evidence.push_str("다른 작업과 시간이 겹쳐 변경 파일이 섞였을 수 있습니다.\n"); }
        if let (Some(history), Some(before), Some(after)) = (&state.history, changes["before"].as_str(), changes["after"].as_str()) {
            files.sort_by_key(|f| !goal::is_code_file(f));
            for file in files.into_iter().take(8) {
                match history.diff(&s.cwd, before, after, file, 6000).await {
                    Ok((diff, _)) => evidence.push_str(&format!("\n파일: {file}\n{}\n", clip(&diff, 6000))),
                    Err(e) => evidence.push_str(&format!("\n파일: {file}\n차이를 읽지 못했습니다: {e}\n")),
                }
            }
        }
    } else {
        evidence.push_str("파일 기록이 없거나 실패했습니다. 변경 파일과 차이를 확인할 수 없습니다.\n");
        if let Some(e) = changes.and_then(|v| v["error"].as_str()) { evidence.push_str(e); }
    }
    let prompt = format!("{REVIEW_MARKER}\n맡긴 일:\n{task}\n\n일꾼 보고:\n{}\n\n{evidence}\n보고와 파일 차이를 검토하세요. 부족한 근거는 추측하지 마세요. JSON만 답하세요:\n{{\"verdict\":\"pass\"|\"fix\"|\"unknown\",\"why\":\"한 문장\",\"points\":[\"고칠 점\", ...]}}", clip(report, 6000));
    let fallback = state.helper_model(session_model);
    let chosen = state.roster_reviewer();
    let auto = chosen.is_none().then(|| state.other_company(Some(worker))).flatten();
    let mut model = chosen.or_else(|| auto.clone()).or_else(|| fallback.clone());
    let mut may_fallback = auto.is_some();
    let mut last = String::new();
    for _ in 0..2 {
        let answer = loop {
            if *cancel.borrow() { return Err("맡긴 일을 중지했습니다".into()); }
            match review_answer(state, "delegate_review", s, &s.cwd, model.as_deref(), &prompt, Some(cancel.clone())).await {
                Ok(text) => break text,
                Err(e) if may_fallback && !*cancel.borrow() => {
                    tracing::warn!("delegate review: automatic reviewer failed: {e:#}");
                    may_fallback = false;
                    model = fallback.clone();
                }
                Err(e) => {
                    tracing::warn!(session = %s.id, "delegate review failed: {e:#}");
                    return Err(format!("검토하지 못했습니다: {}", helper_error_text(&format!("{e:#}"))));
                }
            }
        };
        if let Some(mut v) = parse_review(&answer) {
            v["reviewer"] = json!(model);
            return Ok(v);
        }
        last = answer;
    }
    Ok(json!({ "reviewer": model, "verdict": "unknown", "why": clip(last.trim(), 1000), "points": [] }))
}

fn parse_review(text: &str) -> Option<Value> {
    let mut v = drivetidy::json_in(text)?;
    if !matches!(v["verdict"].as_str()?, "pass" | "fix" | "unknown") || v["why"].as_str()?.trim().is_empty() {
        return None;
    }
    let points: Vec<String> = v["points"].as_array().into_iter().flatten().filter_map(Value::as_str).take(20).map(|p| clip(p, 1000)).collect();
    v["points"] = json!(points);
    v["why"] = json!(clip(v["why"].as_str()?, 1000));
    Some(v)
}

fn clip(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_accepts_missing_points_but_needs_a_verdict_and_reason() {
        for points in ["", ",\"points\":null", ",\"points\":\"없음\"", ",\"points\":[1,\"수정\"]"] {
            let answer = format!("```json\n{{\"verdict\":\"fix\",\"why\":\"파일 확인\"{points}}}\n```");
            let v = parse_review(&answer).unwrap();
            assert!(v["points"].is_array(), "{v}");
            assert!(v["points"].as_array().unwrap().iter().all(Value::is_string), "{v}");
        }
        assert!(parse_review(r#"{"verdict":"maybe","why":"확인"}"#).is_none());
        assert!(parse_review(r#"{"verdict":"pass","why":" "}"#).is_none());
    }
}
