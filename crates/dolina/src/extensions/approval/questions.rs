//! Turn-scoped questions. Answers go back over the waiting tool call only.
//! They never become queued prompts, persisted decisions or permission grants.
use super::*;
use agent_core::{Question, QuestionAnswer, QuestionKind};
use serde_json::json;

const OTHER: &str = "其他回答…";
const LIMIT: Duration = Duration::from_secs(300);
pub(in crate::extensions) const SERVER: &str = "dolina_input";
pub(in crate::extensions) const TOOL: &str = "dolina_ask_user";

pub(in crate::extensions) fn descriptor() -> Value {
    json!({
        "name": TOOL,
        "description":"仅当必须由本人选择、补充信息或操作设备时提问并等待。选项可另填回答。不用于权限审批。任务需要登录时可以要测试账号和验证码。",
        "inputSchema":{"type":"object","additionalProperties":false,"required":["question"],"properties":{
            "question":{"type":"string","minLength":1,"maxLength":240},
            "options":{"type":"array","items":{"type":"string","minLength":1,"maxLength":60},
                "minItems":2,"maxItems":5,"description":"省略时为自由输入题"}
        }},
        "annotations":{"readOnlyHint":true,"destructiveHint":false}
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ask {
    question: String,
    options: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Dialog {
    pub id: u64,
    pub question: Question,
    pub deadline: Instant,
}

fn new_id() -> u64 {
    // Separate from live timeline rows, including after a stage reload.
    u64::MAX - NEXT_PROMPT.fetch_add(1, Ordering::Relaxed)
}

impl Dialog {
    fn parse(args: Value) -> Result<Self> {
        let Ask { question, options } = serde_json::from_value(args).map_err(err)?;
        let title = question.trim();
        if title.is_empty() || title.chars().count() > 240 {
            return Err("请提供简短、明确的问题".into());
        }
        let mut labels = Vec::new();
        let kind = if let Some(options) = options {
            if !(2..=5).contains(&options.len()) {
                return Err("请提供 2 到 5 个选项".into());
            }
            for option in options {
                let label = option.trim();
                if label.is_empty()
                    || label.chars().count() > 60
                    || label == OTHER
                    || labels.iter().any(|v| v == label)
                {
                    return Err("选项须简短、非空且不重复".into());
                }
                labels.push(label.to_owned());
            }
            QuestionKind::Select
        } else {
            QuestionKind::Input
        };
        let id = new_id();
        Ok(Self {
            id,
            deadline: Instant::now() + LIMIT,
            question: Question {
                request_id: format!("dolina-{id}"),
                title: title.into(),
                kind,
                options: labels,
                placeholder: None,
                prefill: None,
                message: None,
                answer: None,
                timeout_ms: Some(LIMIT.as_millis() as u64),
            },
        })
    }
}

impl Gate {
    pub(crate) fn enable_questions(&self) {
        if let Ok(mut state) = self.shared.state.lock() {
            state.questions_enabled = state.epoch.is_some() && state.source_conversation.is_some();
        }
    }

    pub(crate) fn dialog(&self) -> Option<Dialog> {
        let state = self.shared.state.lock().ok()?;
        state
            .dialog
            .as_ref()
            .filter(|d| d.question.answer.is_none() && d.deadline > Instant::now())
            .cloned()
    }

    pub(crate) fn answer_dialog(&self, id: u64, answer: QuestionAnswer) -> bool {
        let Ok(mut state) = self.shared.state.lock() else {
            return false;
        };
        let Some(d) = state.dialog.as_mut() else {
            return false;
        };
        if d.id != id || d.question.answer.is_some() || Instant::now() >= d.deadline {
            return false;
        }
        let q = &mut d.question;
        match &answer {
            QuestionAnswer::Chosen(label)
                if q.kind == QuestionKind::Select && q.options.contains(label) => {}
            QuestionAnswer::Entered(value)
                if matches!(q.kind, QuestionKind::Input | QuestionKind::Select)
                    && !value.trim().is_empty()
                    && value.len() <= 16384 => {}
            QuestionAnswer::Skipped | QuestionAnswer::Cancelled => {}
            _ => return false,
        }
        q.answer = Some(answer);
        state.receipts.intervened = true;
        self.shared.wake.notify_all();
        true
    }
}

impl Client {
    pub(in crate::extensions) fn ask_user(&self, args: &Value) -> Result<Value> {
        self.request(
            Action::AskUser {
                epoch: self.epoch()?,
                args: args.clone(),
            },
            LIMIT + IO_TIMEOUT,
        )?
        .result
        .ok_or("提问没有返回结果")?
    }
}

enum Resolution {
    Answer(QuestionAnswer),
    Changed(Value),
    Duplicate,
}

impl Shared {
    pub(in crate::extensions) fn check_probe(&self, epoch: u64) -> Result<()> {
        let state = self.state.lock().map_err(err)?;
        if state.epoch == Some(epoch)
            && state.questions_enabled
            && state
                .dialog
                .as_ref()
                .is_some_and(|d| d.question.answer.is_none() && Instant::now() < d.deadline)
        {
            Ok(())
        } else {
            Err("问题已结束".into())
        }
    }

    pub(super) fn ask_user(&self, epoch: u64, stream: &TcpStream, args: Value) -> Result<Value> {
        match self.wait_for_answer(epoch, stream, Dialog::parse(args)?, None, || Ok(None))? {
            Resolution::Answer(answer) => Ok(json!({"userAnswer":answer,"answeredAt":agent_core::now_ms()})),
            Resolution::Changed(_) | Resolution::Duplicate => Err("问题已结束".into()),
        }
    }

    // The probe runs outside the gate lock. A change retires the question and
    // returns the fresh tool response, without manufacturing an answer.
    fn wait_for_answer(
        &self,
        epoch: u64,
        stream: &TcpStream,
        dialog: Dialog,
        plugin: Option<((String, String), &str)>,
        mut probe: impl FnMut() -> Result<Option<Value>>,
    ) -> Result<Resolution> {
        let deadline = dialog.deadline;
        stream
            .set_read_timeout(Some(Duration::from_millis(5)))
            .map_err(err)?;
        let mut state = self.state.lock().map_err(err)?;
        if state.epoch != Some(epoch) || !state.questions_enabled {
            return Err("本轮无法提问".into());
        }
        if let Some((key, id)) = &plugin
            && state
                .handled
                .get(key)
                .is_some_and(|ids| ids.contains(*id) || ids.len() >= 128)
        {
            return Ok(Resolution::Duplicate);
        }
        if state.dialog.is_some() {
            return Err("已有问题在等待，请先处理上一题".into());
        }
        state.dialog = Some(dialog);
        let mut last_check = Instant::now();
        let mut change = Ok(None);
        let result = loop {
            if state.epoch != Some(epoch) || !state.questions_enabled {
                return Err("提问已失效".into());
            }
            let d = state.dialog.as_ref().ok_or("提问已取消")?;
            if let Some(answer) = &d.question.answer {
                break Ok(Resolution::Answer(answer.clone()));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break Ok(Resolution::Answer(QuestionAnswer::TimedOut));
            }
            match change {
                Ok(Some(value)) => break Ok(Resolution::Changed(value)),
                Err(error) => break Err(error),
                _ => {}
            }
            if last_check.elapsed() >= Duration::from_secs(1) {
                drop(state);
                change = match stream.peek(&mut [0]) {
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) =>
                    {
                        probe()
                    }
                    _ => Err("提问连接已关闭".into()),
                };
                last_check = Instant::now();
                state = self.state.lock().map_err(err)?;
            } else {
                state = self
                    .wake
                    .wait_timeout(
                        state,
                        remaining.min(Duration::from_secs(1).saturating_sub(last_check.elapsed())),
                    )
                    .map_err(err)?
                    .0;
            }
        };
        if let Some((key, id)) = plugin
            && matches!(result, Ok(Resolution::Answer(_)))
        {
            state.handled.entry(key).or_default().insert(id.to_owned());
        }
        state.dialog = None;
        result
    }
}

impl Shared {
    pub(in crate::extensions) fn question_context(
        &self,
        epoch: u64,
        server: &str,
        tool: &str,
        probe: bool,
    ) -> Option<Value> {
        let state = self.state.lock().ok()?;
        if state.epoch != Some(epoch) || !state.questions_enabled {
            return None;
        }
        let handled = state.handled.get(&(server.into(), tool.into()));
        Some(json!({"probe":probe, "handled":handled}))
    }

    pub(in crate::extensions) fn plugin_question(
        &self,
        epoch: u64,
        stream: &TcpStream,
        server: &str,
        tool: &str,
        mut reply: Value,
        mut probe: impl FnMut(Option<Value>) -> Result<Value>,
    ) -> Result<Value> {
        let Some(request) = take_request(&mut reply) else {
            return Ok(reply);
        };
        let id = request["id"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 160)
            .ok_or("无效的问题标识")?;
        let key = (server.to_owned(), tool.to_owned());
        let prompt = request["question"].as_str().ok_or("缺少问题")?;
        let paused = request["paused"].as_bool().ok_or("缺少人工步骤状态")?;
        let options = if paused {
            ["继续检查", "保持暂停"]
        } else {
            ["已完成", "遇到问题"]
        };
        let mut dialog =
            Dialog::parse(json!({"question":format!("{server} · {prompt}"),"options":options}))?;
        {
            let ms = request["deadlineAt"]
                .as_u64()
                .ok_or("无效的截止时间")?
                .saturating_sub(agent_core::now_ms());
            let remaining = Duration::from_millis(ms).min(LIMIT);
            dialog.deadline = Instant::now() + remaining;
            dialog.question.timeout_ms = Some(remaining.as_millis() as u64);
        }
        let answer = match self.wait_for_answer(epoch, stream, dialog, Some((key, id)), || {
            let mut next = probe(None)?;
            Ok((take_request(&mut next).as_ref() != Some(&request)).then_some(next))
        })? {
            Resolution::Changed(value) => return Ok(value),
            Resolution::Duplicate => return Ok(reply),
            Resolution::Answer(answer) => answer,
        };
        // A control-capable read can receive only a closed set of signals.
        // Free text, approval decisions and credentials never enter this channel.
        let action = match &answer {
            QuestionAnswer::Chosen(label) if !paused && label == "已完成" => Some("recheck"),
            QuestionAnswer::Chosen(label) if !paused && label == "遇到问题" => Some("pause"),
            QuestionAnswer::Chosen(label) if paused && label == "继续检查" => Some("resume"),
            _ => None,
        };
        let mut feedback = None;
        if let Some(action) = action {
            self.check(epoch)?;
            match probe(Some(json!({"id":id,"action":action}))) {
                Ok(mut fresh) => {
                    take_request(&mut fresh);
                    reply = fresh;
                }
                Err(_) => feedback = Some("未确认操作结果，重新读取状态，不能假定已执行"),
            }
            self.check(epoch)?;
        }
        let advice = feedback.unwrap_or(match action {
            Some("pause") => "先核对暂停结果并协助排查。需要恢复时再查状态，由用户选择继续检查。",
            Some(_) => "核对最新状态。未通过时诊断缺口，不能把回答当成验证或授权。",
            None if paused => "未请求恢复，尊重暂停状态，避免重复询问。",
            None => "核实实际结果，跳过或超时不能代替验证或授权。",
        });
        let content = reply["content"].as_array_mut().ok_or("无效的插件响应")?;
        content.push(json!({"type":"text","text":json!({
            "question":prompt, "userAnswer":answer,
            "next":advice
        }).to_string()}));
        Ok(reply)
    }
}

fn take_request(reply: &mut Value) -> Option<Value> {
    if reply["isError"] == true {
        return None;
    }
    reply
        .get_mut("_meta")?
        .as_object_mut()?
        .remove("dolina/userInput")
}

#[cfg(test)]
impl Gate {
    pub(crate) fn question_for_test(&self, args: Value) -> std::thread::JoinHandle<Result<Value>> {
        let client = self.client();
        std::thread::spawn(move || client.ask_user(&args))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gate() -> Gate {
        let gate = Gate::listen().unwrap();
        gate.begin_turn(true, true, Some(uuid::Uuid::new_v4()), false);
        gate.enable_questions();
        gate
    }

    fn wait(gate: &Gate) -> Dialog {
        let until = Instant::now() + Duration::from_secs(4);
        loop {
            if let Some(d) = gate.dialog() {
                return d;
            }
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn socket_answer_is_scoped_validated_and_never_approves() {
        let g = gate();
        let q = json!({"question":"选哪一个？","options":["一","二"]});
        let worker = g.question_for_test(q.clone());
        let first = wait(&g);
        assert!(g.client().ask_user(&q).is_err());
        assert!(g.pending().is_none());
        assert!(!g.answer_dialog(first.id, QuestionAnswer::Chosen("三".into())));
        assert!(!g.answer_dialog(first.id, QuestionAnswer::Chosen(OTHER.into())));
        assert!(!g.answer_dialog(first.id, QuestionAnswer::Entered("  ".into())));
        assert!(!g.answer_dialog(first.id, QuestionAnswer::Entered("x".repeat(16385))));
        assert_eq!(wait(&g), first);
        assert!(g.answer_dialog(first.id, QuestionAnswer::Entered("第三种".into())));
        assert!(!g.answer_dialog(first.id, QuestionAnswer::Skipped));
        assert_eq!(
            worker.join().unwrap().unwrap()["userAnswer"],
            json!({"kind":"entered","value":"第三种"})
        );
        assert!(g.take_events().is_empty());
        assert!(g.dialog().is_none());
    }

    #[test]
    fn disabled_stopped_and_new_turns_cannot_receive_stale_answers() {
        let g = gate();
        let args = json!({"question":"哪个批次？"});
        for invalid in [
            json!({"question":" "}),
            json!({"question":"?","options":["a"," a"]}),
            json!({"question":"?","allow":true}),
        ] {
            assert!(g.client().ask_user(&invalid).is_err());
        }
        let pending = g.question_for_test(args.clone());
        let id = wait(&g).id;
        g.begin_turn(true, true, Some(uuid::Uuid::new_v4()), false);
        assert!(pending.join().unwrap().is_err());
        assert!(!g.answer_dialog(id, QuestionAnswer::Skipped));
        assert!(g.client().ask_user(&args).is_err());
        g.enable_questions();
        let pending = g.question_for_test(args.clone());
        let next = wait(&g).id;
        assert!(g.answer_dialog(next, QuestionAnswer::Skipped));
        assert_eq!(
            pending.join().unwrap().unwrap()["userAnswer"]["kind"],
            "skipped"
        );
        let pending = g.question_for_test(args.clone());
        wait(&g);
        g.stop();
        assert!(pending.join().unwrap().is_err());
        g.begin_turn(false, false, None, false);
        g.enable_questions();
        assert!(g.client().ask_user(&args).is_err());
        g.begin_turn(false, false, Some(uuid::Uuid::new_v4()), false);
        g.enable_questions();
        let read_only = g.question_for_test(args);
        assert!(g.answer_dialog(wait(&g).id, QuestionAnswer::Entered("只看".into())));
        assert!(read_only.join().unwrap().is_ok());
        let state = g.shared.state.lock().unwrap();
        assert!(!state.allow_writes && !state.work_enabled && !state.project_rules);
    }

    #[test]
    fn timeout_and_caller_disconnect_release_the_slot_without_consent() {
        let g = gate();
        let epoch = g.client().epoch().unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let caller = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (stream, _) = listener.accept().unwrap();
        let mut dialog = Dialog::parse(json!({"question":"完成了吗？"})).unwrap();
        dialog.deadline = Instant::now() + Duration::from_millis(10);
        assert!(matches!(
            g.shared
                .wait_for_answer(epoch, &stream, dialog, None, || Ok(None))
                .unwrap(),
            Resolution::Answer(QuestionAnswer::TimedOut)
        ));
        assert!(g.dialog().is_none());
        drop(caller);
        assert!(
            g.shared
                .ask_user(epoch, &stream, json!({"question":"下一题"}))
                .is_err()
        );
        assert!(g.dialog().is_none());
        assert!(g.take_events().is_empty());
    }

    #[test]
    fn plugin_wait_resolves_by_signal_or_fresh_status_without_forwarding_answer_text() {
        for manual in [true, false] {
            let g = gate();
            let epoch = g.client().epoch().unwrap();
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let _caller = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            let (stream, _) = listener.accept().unwrap();
            let state = g.shared.clone();
            let worker = std::thread::spawn(move || {
                let request = json!({"_meta":{"dolina/userInput":{"id":"run:1","question":"请在手机上登录","paused":false,"deadlineAt":agent_core::now_ms()+15000}},"content":[{"type":"text","text":"running"}]});
                state.plugin_question(epoch, &stream, "lab", "status", request, |signal| {
                    if manual {
                        assert_eq!(signal, Some(json!({"id":"run:1","action":"pause"})));
                    } else {
                        assert!(signal.is_none());
                    }
                    Ok(json!({"content":[{"type":"text","text":"finished"}]}))
                })
            });
            let dialog = wait(&g);
            if manual {
                assert!(g.answer_dialog(dialog.id, QuestionAnswer::Chosen("遇到问题".into())));
            }
            let result = worker.join().unwrap().unwrap();
            let context = g
                .shared
                .question_context(epoch, "lab", "status", true)
                .unwrap();
            if manual {
                assert!(
                    result["content"][1]["text"]
                        .as_str()
                        .unwrap()
                        .contains("遇到问题")
                );
                assert_eq!(context["handled"], json!(["run:1"]));
                assert!(!context.to_string().contains("遇到问题"));
            } else {
                assert_eq!(result["content"][0]["text"], "finished");
                assert!(context["handled"].is_null());
            }
            assert!(g.dialog().is_none());
            assert!(!g.answer_dialog(dialog.id, QuestionAnswer::Skipped));
        }
    }
    #[test]
    fn plugin_controls_preserve_deadline_validate_the_step_and_keep_text_private() {
        for (paused, label, action) in [
            (false, "已完成", Some("recheck")),
            (false, "遇到问题", Some("pause")),
            (true, "继续检查", Some("resume")),
            (true, "保持暂停", None),
            (false, OTHER, None),
        ] {
            let g = gate();
            let epoch = g.client().epoch().unwrap();
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let _caller = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            let (stream, _) = listener.accept().unwrap();
            let shared = g.shared.clone();
            let worker = std::thread::spawn(move || {
                let input = json!({"id":"operation-8","question":"请检查设备",
                    "paused":paused,"deadlineAt":agent_core::now_ms()+15000});
                let msg = json!({"content":[{"type":"text","text":"old"}],"_meta":{"dolina/userInput":input}});
                shared.plugin_question(epoch, &stream, "service", "status", msg.clone(), |signal| {
                    let Some(signal) = signal else {
                        return Ok(msg.clone());
                    };
                    assert_eq!(signal, json!({"action":action.unwrap(),"id":"operation-8"}));
                    Ok(json!({"content":[{"type":"text","text":"fresh"}]}))
                })
            });
            let dialog = wait(&g);
            assert!(
                dialog.deadline.saturating_duration_since(Instant::now())
                    <= Duration::from_secs(15)
            );
            let answer = if label == OTHER { QuestionAnswer::Entered("private".into()) }
                else { QuestionAnswer::Chosen(label.into()) };
            assert!(g.answer_dialog(dialog.id, answer));
            let result = worker.join().unwrap().unwrap();
            assert_eq!(
                result["content"][0]["text"],
                if action.is_some() { "fresh" } else { "old" }
            );
            assert!(
                result["content"][1]["text"]
                    .as_str()
                    .unwrap()
                    .contains("userAnswer")
            );
        }
    }
}
