//! Cards that belong to the disclosure of a single tool, even inside a group.
use super::*;

pub(super) fn row(
    session: &Entity<Session>,
    id: u64,
    tool: &Tool,
    open: bool,
    fold: Fold,
    note: Option<&'static str>,
    cx: &App,
) -> AnyElement {
    let title = mcp_title(tool).map_or_else(|| tool.name.clone(), |(source, action)| format!("{source} · {action}"));
    let font = mono(cx);
    let target = session.clone();
    let head = disclosure(("step-card", id), move |header, alpha| {
        header
            .aria_expanded(open)
            .on_click(move |_, _, cx| {
                if !open {
                    anchor_on_open(&target, cx);
                }
                target.update(cx, |session, cx| session.toggle_expanded(id, cx));
            })
            .text_size(px(13.5))
            .aria_label(format!("调用了 {title}"))
            .child(icon(Lucide::Wrench).size(px(16.)).text_color(color(theme::FAINT)))
            .child(div().flex_none().child("调用了"))
            .child(div().min_w_0().truncate().font_family(font).text_size(px(13.)).child(title))
            .children(step_group::approval_mark(note, false))
            .child(disclosure_chevron(fold.angle, alpha))
    });
    v_flex()
        .w_full()
        .child(head)
        .when(fold.height > 0., |line| {
            let body = div()
                .w_full()
                .pt(px(8.))
                .pb(px(2.))
                .when(open && fold.height < 1., |body| {
                    // The list can resume following after measuring a frame
                    // with zero reveal height. Re-anchor after list layout.
                    let target = session.clone();
                    body.on_children_prepainted(move |_, _, cx| {
                        let target = target.clone();
                        cx.defer(move |cx| anchor_on_open(&target, cx));
                    })
                })
                .id(("step-card-content", id))
                .test_support()
                .child(Receipt {
                    session: session.clone(),
                    id,
                });
            line.child(reveal(("step-card-body", id), fold, body.into_any_element()))
        })
        .into_any_element()
}

// Expanding a report is a reading action. Keep the current row in place even
// if the transcript was following the tail when the user clicked.
fn anchor_on_open(session: &Entity<Session>, cx: &mut App) {
    let scroller = &session.read(cx).scroller;
    if scroller.read(cx).is_following_tail() {
        let scroller = scroller.clone();
        scroller.update(cx, |s, cx| s.scroll_to_offset(s.logical_scroll_top(), cx));
    }
}

// Defer the factory until the row is open. Look up the receipt by stable item
// id so the list can regroup and recycle rows without copying closed reports.
#[derive(IntoElement)]
struct Receipt {
    session: Entity<Session>,
    id: u64,
}

impl gpui_kit::RenderOnce for Receipt {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self { session, id } = self;
        let state = session.read(cx);
        let Some(ItemKind::Tool(tool)) = state.index_of(id).map(|i| &state.items[i].kind) else {
            return div().into_any_element();
        };
        let Some((server, call)) = service_call(tool) else {
            return div().into_any_element();
        };
        let project = state.project().to_owned();
        let (server, method, output) = (server.to_owned(), call.method.to_owned(), call.output.to_owned());
        crate::workspace::plugin_surface::conversation_card(
            format!("plugin-card-{:?}-{id}", session.entity_id()),
            &project,
            &server,
            &method,
            &output,
            window,
            cx,
        )
        .unwrap_or_else(|| {
            // A plugin can decline a malformed or obsolete receipt.
            let text = output.lines().take(OUTPUT_LINES).collect::<Vec<_>>().join("\n");
            let content = div()
                .font_family(mono(cx))
                .text_size(px(12.5))
                .line_height(relative(1.75))
                .text_color(color(theme::MUTED))
                .child(text);
            TimelineScroll::item(&session, ("tool-output", id), "工具输出", OUTPUT_HEIGHT, content).into_any_element()
        })
    }
}

// Plugin heights depend on the available width and the plugin's own layout.
// Clip only during the transition. Fully open rows always lay out naturally,
// including the first frame after scrolling back into the virtual list.
pub(super) fn reveal(id: (&'static str, u64), fold: Fold, body: AnyElement) -> AnyElement {
    Reveal { id, fold, body }.into_any_element()
}

#[derive(IntoElement)]
struct Reveal {
    id: (&'static str, u64),
    fold: Fold,
    body: AnyElement,
}

impl gpui_kit::RenderOnce for Reveal {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let height = window.use_keyed_state(self.id, cx, |_, _| Rc::new(std::cell::Cell::new(px(0.))));
        let height = height.read(cx).clone();
        let current = height.get() * self.fold.height;
        div()
            .w_full()
            .opacity(self.fold.alpha)
            .when(self.fold.height < 1., |d| d.h(current).overflow_hidden())
            .on_children_prepainted(move |bounds, _, _| {
                if let Some(child) = bounds.first() {
                    height.set(child.size.height);
                }
            })
            .child(div().w_full().flex_none().child(self.body))
    }
}
