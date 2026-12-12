use std::{collections::{HashMap, HashSet}, path::{Path, PathBuf}};

use agent_core::{ConversationId, ItemKind, Level};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, Styled as _,
    TestSupportExt as _, WeakEntity, div, px, relative,
    assets::IconName as Icon,
    component::{Icon as Glyph, h_flex, v_flex},
    prelude::FluentBuilder as _,
};
use peregrine_plugin_api::{blocks::{Block, Content, TurnEnd}, ui::Tree};
use serde::{Deserialize, Serialize};

use crate::{
    extensions,
    plugins::worker::pages::{BlockTarget, block_targets},
    session::{Session, SessionEvent},
    task_card::card_button,
    task_sources::{answer_digest, read},
    theme::{self, color},
    workspace::{Workspace, plugin_surface::draw_component},
};

const MAX_CARDS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Fault { Render, Unconfirmed }

#[derive(Clone, Serialize, Deserialize)]
struct Card {
    id: ConversationId,
    row: usize,
    answer: String,
    plugin: String,
    provider: String,
    block: Block,
    lease: String,
    event: TurnEnd,
    content: Option<Content>,
    fault: Option<Fault>,
    generation: u64,
}

#[derive(Default)]
pub(crate) struct Cards {
    list: Vec<Card>,
    preparing: HashSet<(usize, String, String)>,
    busy: HashSet<ConversationId>,
}

fn file(id: ConversationId) -> PathBuf {
    crate::host::data_dir().join("conversations").join(id.to_string()).join("message-blocks.json")
}

impl Cards {
    pub(crate) fn load(id: ConversationId) -> Self {
        Self { list: read(&file(id), (MAX_CARDS * (peregrine_plugin_api::blocks::MAX_BYTES + 2048)) as u64).unwrap_or_default(),
            ..Self::default() }
    }

    fn save(&self, id: ConversationId) -> Result<(), String> {
        let bytes = serde_json::to_vec(&self.list).map_err(extensions::err)?;
        extensions::write_private(&file(id), &bytes)
    }

    fn replace(&mut self, id: ConversationId, card: &Card) -> Result<(), String> {
        let Some(index) = self.list.iter().position(|previous| previous.id == card.id) else {
            return Err("卡片已不在当前对话".into());
        };
        let previous = std::mem::replace(&mut self.list[index], card.clone());
        if let Err(error) = self.save(id) {
            self.list[index] = previous;
            return Err(error);
        }
        Ok(())
    }

    fn push(&mut self, id: ConversationId, card: Card) -> Result<(), String> {
        if self.list.len() >= MAX_CARDS { return Ok(()); }
        self.list.push(card);
        if let Err(error) = self.save(id) {
            self.list.pop();
            return Err(error);
        }
        Ok(())
    }
}

fn matches_answer(session: &Session, card: &Card) -> bool {
    session.items.get(card.row).is_some_and(|item| {
        matches!(&item.kind, ItemKind::Assistant { text, streaming: false } if answer_digest(text) == card.answer)
    })
}

fn targets(project: &Path) -> HashMap<(String, String), BlockTarget> {
    block_targets(&extensions::root(), project).into_iter().map(|target| {
        ((target.page.plugin.clone(), target.block.id.clone()), target)
    }).collect()
}

fn current(targets: &HashMap<(String, String), BlockTarget>, card: &Card) -> Option<BlockTarget> {
    targets.get(&(card.plugin.clone(), card.block.id.clone()))
        .filter(|target| target.block == card.block && target.revision() == card.lease).cloned()
}

pub(crate) fn offer(session: &mut Session, cx: &mut Context<Session>) {
    if session.message_blocks.list.len() >= MAX_CARDS { return; }
    let Some(id) = session.conversation_id() else { return; };
    let Some(user) = session.items.iter().rposition(|item| matches!(item.kind, ItemKind::User { .. })) else { return; };
    if session.items[user + 1..].iter().any(|item| matches!(item.kind, ItemKind::Notice { level: Level::Error, .. })) {
        return;
    }
    let Some((row, answer)) = session.items.iter().enumerate().skip(user + 1).rev().find_map(|(row, item)| {
        match &item.kind {
            ItemKind::Assistant { text, streaming: false } if !text.trim().is_empty() => Some((row, answer_digest(text))),
            _ => None,
        }
    }) else { return; };
    let root = extensions::root();
    let project = extensions::canonical(session.project());
    let event = TurnEnd { agent: session.descriptor().id.to_owned(), turn: session.turns() };
    for target in block_targets(&root, &project) {
        let key = (row, target.page.plugin.clone(), target.block.id.clone());
        let cards = &mut session.message_blocks;
        if cards.list.iter().any(|card| card.row == row && card.answer == answer
            && card.plugin == key.1 && card.block.id == key.2) || !cards.preparing.insert(key.clone())
        {
            continue;
        }
        let mut card = Card { id: ConversationId::new_v4(), row, answer: answer.clone(), plugin: target.page.plugin.clone(),
            provider: target.page.name.clone(), lease: target.revision(), block: target.block.clone(), event: event.clone(),
            content: None, fault: None, generation: 0 };
        let root = root.clone();
        cx.spawn(async move |session, cx| {
            let result = cx.background_spawn({
                let event = card.event.clone();
                async move { target.render(&root, &event, None) }
            }).await;
            if let Ok(None) = result {
                let _ = session.update(cx, |state, _| { state.message_blocks.preparing.remove(&key); });
                return;
            }
            match result {
                Ok(content) => card.content = content,
                Err(_) => card.fault = Some(Fault::Render),
            }
            let _ = session.update(cx, |state, cx| {
                state.message_blocks.preparing.remove(&key);
                if state.conversation_id() != Some(id) || !matches_answer(state, &card) { return; }
                let project = extensions::canonical(state.project());
                if current(&targets(&project), &card).is_none() { return; }
                if state.message_blocks.push(id, card).is_ok() { state.refresh_task_card(row, cx); }
            });
        }).detach();
    }
}

fn run(session: &Entity<Session>, id: ConversationId, generation: u64, action: Option<&str>, cx: &mut App) {
    session.update(cx, |state, cx| {
        let Some(conversation) = state.conversation_id() else { return; };
        let Some(mut card) = state.message_blocks.list.iter()
            .find(|card| card.id == id && card.generation == generation).cloned() else { return; };
        if state.archived() || state.message_blocks.busy.contains(&id) || !matches_answer(state, &card) { return; }
        let project = extensions::canonical(state.project());
        let Some(target) = current(&targets(&project), &card) else { return; };
        let payload = match action {
            Some(action) if card.fault.is_none() => {
                let Some(content) = card.content.as_ref() else { return; };
                if Tree::decode(&content.tree).and_then(|tree| tree.authorize_action(action)).is_err() { return; }
                Some((content.clone(), action.to_owned()))
            }
            None if card.fault == Some(Fault::Render) => None,
            _ => return,
        };
        card.generation += 1;
        if payload.is_some() {
            card.fault = Some(Fault::Unconfirmed);
            if state.message_blocks.replace(conversation, &card).is_err() {
                cx.emit(SessionEvent::Notify("无法保存卡片操作记录".into()));
                return;
            }
        }
        let row = card.row;
        let is_action = payload.is_some();
        state.message_blocks.busy.insert(id);
        state.refresh_task_card(row, cx);
        cx.spawn(async move |session, cx| {
            let event = card.event.clone();
            let result = cx.background_spawn(async move {
                target.render(&extensions::root(), &event, payload.as_ref().map(|(content, action)| (content, action.as_str())))
            }).await;
            let _ = session.update(cx, |state, cx| {
                state.message_blocks.busy.remove(&id);
                if state.conversation_id() != Some(conversation) || !matches_answer(state, &card) { return; }
                if let Ok(Some(content)) = result {
                    card.content = Some(content);
                    card.fault = None;
                } else {
                    card.fault = Some(if is_action { Fault::Unconfirmed } else { Fault::Render });
                }
                if state.message_blocks.replace(conversation, &card).is_err() {
                    cx.emit(SessionEvent::Notify("无法保存消息卡片".into()));
                }
                state.refresh_task_card(row, cx);
            });
        }).detach();
    });
}

pub(crate) fn render(session: &Entity<Session>, workspace: &WeakEntity<Workspace>, row: usize, cx: &mut App) -> Option<AnyElement> {
    let state = session.read(cx);
    let cards = state.message_blocks.list.iter().filter(|card| card.row == row && matches_answer(state, card)).collect::<Vec<_>>();
    if cards.is_empty() { return None; }
    let project = extensions::canonical(state.project());
    let targets = targets(&project);
    let body = v_flex().gap(px(8.)).mb(px(20.)).children(cards.into_iter().map(|card| {
        let active = !state.archived() && current(&targets, card).is_some();
        let busy = state.message_blocks.busy.contains(&card.id);
        let id = card.id;
        let generation = card.generation;
        let tree = card.content.as_ref().and_then(|content| Tree::decode(&content.tree).ok());
        let status = if busy { "正在读取…" } else if !active { "插件不可用" } else {
            match card.fault { Some(Fault::Render) => "卡片出错", Some(Fault::Unconfirmed) => "操作结果待核对", None => "" }
        };
        let content = if active && !busy && card.fault.is_none() && let Some(tree) = tree {
            draw_component(&tree.root, &mut |label, action, disabled| {
                if disabled {
                    return div().text_size(px(12.)).text_color(color(theme::FAINT)).child(label.to_owned()).into_any_element();
                }
                let session = session.clone();
                let action = action.to_owned();
                card_button(format!("message-block-action-{id}-{action}"), None, label.to_owned().into(), false,
                    move |_, cx| run(&session, id, generation, Some(&action), cx))
            })
        } else {
            div().text_size(px(13.)).line_height(relative(1.55)).text_color(color(theme::MUTED))
                .child(card.content.as_ref().map(|content| content.text.as_str()).unwrap_or("未收到卡片内容，原有对话不受影响。").to_owned())
                .into_any_element()
        };
        let source = session.clone();
        let plugin = card.plugin.clone();
        let workspace = workspace.clone();
        v_flex().id(format!("message-block-{id}")).test_support().rounded(px(12.)).border_1().border_color(color(theme::LINE)).bg(color(theme::LANE))
            .child(h_flex().h(px(38.)).px(px(14.)).gap(px(8.)).border_b_1().border_color(color(theme::LINE_SOFT))
                .child(Glyph::new(if active { Icon::FileText } else { Icon::Lock }).size(px(14.)).text_color(color(theme::ACCENT_TEXT)))
                .child(div().text_size(px(12.)).text_color(color(theme::FAINT)).truncate().child(card.provider.clone()))
                .child(div().flex_1().min_w_0().truncate().text_size(px(13.)).font_weight(FontWeight::MEDIUM).child(card.block.title.clone()))
                .child(div().text_size(px(11.5)).text_color(color(theme::MUTED)).child(status)))
            .child(div().px(px(14.)).py(px(12.)).child(content))
            .child(h_flex().px(px(14.)).pb(px(12.)).gap(px(8.)).flex_wrap()
                .when(active && !busy && card.fault == Some(Fault::Render), |footer| footer.child(
                    card_button(format!("message-block-retry-{id}"), Some(Icon::RefreshCw), "重试".into(), false,
                        move |_, cx| run(&source, id, generation, None, cx))))
                .when(!active, |footer| footer.child(card_button(format!("message-block-manage-{id}"), Some(Icon::Settings),
                    "管理插件".into(), false, move |window, cx| {
                        let _ = workspace.update(cx, |workspace, cx| extensions::settings::show_page_permissions(workspace, &plugin, window, cx));
                    })))
                .child(div().flex_1())
                .child(div().text_size(px(11.5)).text_color(color(theme::FAINT)).child("插件卡片 · 不发给 Agent")))
    }));
    Some(body.into_any_element())
}
