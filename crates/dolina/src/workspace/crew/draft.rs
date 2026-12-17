//! 用 AI 起草智能体 / 团队: the current agent drafts from a description, then the
//! draft opens in 审核智能体草稿 or, for a team, unsaved on the flow canvas.

use super::*;
use super::ask::{self, Ask, Asking};
use super::editor::{area_input, field, frame, open};
use crate::crew::{Seat, Stage};
use gpui_kit::component::input::TextareaState;

const LABELS: [&str; 2] = ["描述你想要的智能体", "描述你想要的团队"];
const EXAMPLES: [&str; 2] = [
    "创建一个上线检查员，核对退款变更的回滚方案，给出证据和未验证项。",
    "让需求、测试和幂等键审查员并行检查退款变更，有风险时由我确认，再让架构师复核。",
];
const NOTE: &str = "由当前 Agent 根据这段描述起草，不读取项目，也不会自动保存或执行。";

pub(super) struct Drafter {
    owner: WeakEntity<Workspace>,
    focus: FocusHandle,
    team: bool,
    request: Entity<TextareaState>,
    ask: Option<Ask>,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl Asking for Drafter {
    fn asking(&mut self) -> &mut Option<Ask> { &mut self.ask }
}

/// Names already saved, so the draft does not land on 名称重复 at the first save.
fn taken(names: &[String]) -> String {
    if names.is_empty() { return String::new(); }
    format!("\n名称不能和这些已有名称相同：{}\n", names.join("、"))
}

fn role_prompt(request: &str, names: &[String]) -> String {
    let taken = taken(names);
    format!("你在帮用户起草一个可复用的智能体角色。只根据下面的描述起草，不要读文件、不要运行命令。\n\n描述：{request}\n{taken}\n\
        只回复一个 JSON 对象，不要其他文字：\n\
        {{\"name\": \"2 到 12 个字的中文名称\", \"desc\": \"什么时候找它，不超过 48 字\", \
        \"task\": \"角色指令：职责、限制和交付要求，要求注明证据和不确定项，不超过 600 字\"}}")
}

fn team_prompt(request: &str, roles: &[data::Role], names: &[String]) -> String {
    let list: String = roles.iter().map(|role| format!("- {}：{}\n", role.name, role.desc)).collect();
    let taken = taken(names);
    format!("你在帮用户把已有的智能体编排成一个固定流程。只根据下面的描述起草，不要读文件、不要运行命令。\n\n\
        可用的智能体（只能用这些名称）：\n{list}\n描述：{request}\n{taken}\n\
        只回复一个 JSON 对象，不要其他文字：\n\
        {{\"name\": \"不超过 12 个字的团队名称\", \"stages\": [{{\"members\": [\"智能体名称\"], \"condition\": false, \"approval\": false}}]}}\n\
        规则：按执行顺序列出 1 到 4 个阶段，同一阶段的成员并行，每个阶段 1 到 3 位且不重复；\
        condition 表示只有上一阶段报告风险时才执行，approval 表示执行前先请用户确认；第一阶段两者都是 false。")
}

/// The role in a reply, ready for 审核智能体草稿.
fn read_role(text: &str) -> Option<data::Role> {
    let map = ask::object(text)?;
    let get = |key: &str| map.get(key).and_then(|value| value.as_str()).unwrap_or_default().to_owned();
    let name = ask::clip(&get("name"), data::NAME_MAX);
    let task = ask::clip(&get("task"), data::TASK_MAX);
    if name.is_empty() || task.is_empty() { return None; }
    let desc = match ask::clip(&get("desc"), 48) { desc if desc.is_empty() => ask::clip(&task, 48), desc => desc };
    Some(data::Role { id: data::new_id(), version: 0, name, desc, task, glyph: Glyph::Sparkle, hue: Hue::Violet, engine: String::new(), auto: true, access: data::Access::Inherit, tools: data::Tools::Search, ..Default::default() })
}

/// The flow in a reply, using only roles that exist.
fn read_team(text: &str, roles: &[data::Role]) -> Option<Team> {
    let map = ask::object(text)?;
    let mut steps: Vec<Stage> = vec![];
    for stage in map.get("stages")?.as_array()?.iter().take(4) {
        let mut seats: Vec<Seat> = vec![];
        for name in stage.get("members").and_then(|members| members.as_array()).into_iter().flatten().filter_map(|name| name.as_str()) {
            let Some(role) = roles.iter().find(|role| role.name == name.trim()) else { continue };
            if seats.len() < data::STAGE_MAX && !seats.iter().any(|seat| seat.pin.id == role.id) {
                seats.push(Seat { pin: role.pin(), task: role.task.clone(), files: false });
            }
        }
        if seats.is_empty() { continue; }
        let flag = |key: &str| stage.get(key).and_then(|value| value.as_bool()).unwrap_or(false);
        let first = steps.is_empty();
        steps.push(Stage { condition: !first && flag("condition"), approval: !first && flag("approval"), share: !first, ..Stage::new(seats) });
    }
    if steps.is_empty() { return None; }
    let name = match ask::clip(map.get("name").and_then(|name| name.as_str()).unwrap_or_default(), data::NAME_MAX) {
        name if name.is_empty() => "协作草稿".to_owned(),
        name => name,
    };
    Some(Team { id: data::new_id(), version: 0, name, how: How::Flow, members: vec![], steps, limit: 3, timeout: 10, partial: true, saved: 0 })
}

impl Drafter {
    fn roles(&self, cx: &App) -> Vec<data::Role> {
        self.owner.upgrade().and_then(|owner| owner.read(cx).crew.library.as_ref().map(|library| library.roles().into_iter().cloned().collect()))
            .unwrap_or_default()
    }

    fn generate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ask.is_some() { return; }
        let text = self.request.read(cx).value().trim().to_owned();
        if text.is_empty() { return self.fail("请先描述任务。", cx); }
        let Some(owner) = self.owner.upgrade() else { return };
        let roles = self.roles(cx);
        if self.team && roles.is_empty() { return self.fail("还没有智能体。先创建智能体，再起草团队。", cx); }
        let names: Vec<String> = owner.read(cx).crew.library.as_ref().map(|library| if self.team {
            library.teams().into_iter().map(|team| team.name.clone()).collect()
        } else {
            library.roles().into_iter().map(|role| role.name.clone()).collect()
        }).unwrap_or_default();
        let prompt = if self.team { team_prompt(&text, &roles, &names) } else { role_prompt(&text, &names) };
        let (agent, model) = ask::current_agent(&owner, cx);
        match Ask::start(&self.owner, agent, model, prompt, window, cx, |this: &mut Drafter, reply, window, cx| this.finish(reply, window, cx)) {
            Ok(ask) => { self.ask = Some(ask); self.error = None; }
            Err(error) => self.error = Some(error.into()),
        }
        cx.notify();
    }

    fn finish(&mut self, reply: Result<String, String>, window: &mut Window, cx: &mut Context<Self>) {
        let reply = match reply { Ok(reply) => reply, Err(error) => return self.fail(format!("没有生成草稿：{error}"), cx) };
        let owner = self.owner.clone();
        if self.team {
            let Some(team) = read_team(&reply, &self.roles(cx)) else { return self.fail("没有生成可用的流程，请换个说法再试。", cx) };
            window.close_dialog(cx);
            // Closing the dialog hands focus back later, so open the canvas after it.
            window.defer(cx, move |window, cx| { owner.update(cx, |workspace, cx| workspace.crew_flow(team, true, window, cx)).ok(); });
        } else {
            let Some(role) = read_role(&reply) else { return self.fail("没有生成可用的草稿，请换个说法再试。", cx) };
            window.close_dialog(cx);
            window.defer(cx, move |window, cx| { owner.update(cx, |workspace, cx| workspace.open_role(role, super::editor::Origin::Draft, window, cx)).ok(); });
        }
    }

    fn fail(&mut self, error: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.error = Some(error.into());
        cx.notify();
    }
}

impl Render for Drafter {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let kind = usize::from(self.team);
        let busy = self.ask.is_some();
        let body = v_flex()
            .child(field(LABELS[kind], area_input(&self.request, LABELS[kind], EXAMPLES[kind], 4., window, cx)))
            .child(h_flex().child(action("crew-draft-example", "填入示例", Some(Lucide::Sparkle), Kind::Ghost, true)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.request.update(cx, |request, cx| request.set_value(EXAMPLES[kind].to_owned(), window, cx));
                    this.error = None;
                    cx.notify();
                }))))
            .child(note(NOTE, false, Lucide::Shield));
        let generate = action("crew-draft-generate", if busy { "正在起草…" } else { "生成草稿" }, (!busy).then_some(Lucide::Wand), Kind::Primary, false)
            .when(busy, |button| button.opacity(0.6).cursor_default())
            .on_click(cx.listener(|this, _, window, cx| this.generate(window, cx)));
        let footer = h_flex()
            .child(action("crew-draft-cancel", "取消", None, Kind::Ghost, false).on_click(|_, window, cx| window.close_dialog(cx)))
            .child(generate);
        frame("crew-draft", format!("用 AI 起草{}", NOUNS[kind]), &self.focus, body, self.error.clone(), footer, window)
    }
}

impl Workspace {
    pub(super) fn crew_ai(&mut self, team: bool, window: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.entity().downgrade();
        let view = cx.new(|cx| {
            let request = cx.new(|cx| TextareaState::new(window, cx));
            let refresh = cx.subscribe(&request, |this: &mut Drafter, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) { this.error = None; }
                cx.notify();
            });
            Drafter { owner, focus: cx.focus_handle(), team, request, ask: None, error: None, _subscriptions: vec![refresh] }
        });
        let focus = view.read(cx).request.read(cx).focus_handle(cx);
        open(view, 514., focus, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn role(name: &str) -> data::Role {
        data::Role { id: data::new_id(), version: 1, name: name.into(), task: format!("{name}的指令"), ..Default::default() }
    }

    #[test]
    fn prompts_list_the_names_already_in_use() {
        let names = ["退款变更审查组".to_owned(), "上线复核".to_owned()];
        assert!(team_prompt("复核退款", &[role("需求审查员")], &names).contains("已有名称相同：退款变更审查组、上线复核"));
        assert!(role_prompt("上线检查员", &names[..1]).contains("已有名称相同：退款变更审查组"));
        assert!(!role_prompt("上线检查员", &[]).contains("已有名称"));
    }

    #[test]
    fn a_fenced_role_reply_becomes_a_violet_draft() {
        let role = read_role("好的：\n```json\n{\"name\":\"上线检查员\",\"desc\":\"\",\"task\":\"核对回滚方案。\"}\n```").unwrap();
        assert_eq!((role.name.as_str(), role.desc.as_str(), role.version), ("上线检查员", "核对回滚方案。", 0));
        assert_eq!(role.access, data::Access::Inherit);
        assert_eq!((role.glyph, role.hue), (Glyph::Sparkle, Hue::Violet));
        assert!(read_role("{\"name\":\"\",\"task\":\"x\"}").is_none());
    }

    #[test]
    fn a_team_reply_keeps_known_members_and_stage_rules() {
        let roles = [role("需求审查员"), role("测试审查员"), role("架构师")];
        let text = r#"{"name":"退款风险复核","stages":[
            {"members":["需求审查员","测试审查员","不存在","需求审查员"],"condition":true,"approval":true},
            {"members":["幽灵"]},
            {"members":["架构师"],"condition":true,"approval":true}]}"#;
        let team = read_team(text, &roles).unwrap();
        assert_eq!(team.steps.len(), 2);
        assert_eq!(team.steps[0].seats.len(), 2);
        assert!(!team.steps[0].condition && !team.steps[0].approval && !team.steps[0].share);
        assert!(team.steps[1].condition && team.steps[1].approval && team.steps[1].share);
        assert_eq!((team.how, team.version), (How::Flow, 0));
        assert!(read_team(r#"{"stages":[{"members":["幽灵"]}]}"#, &roles).is_none());
    }
}
