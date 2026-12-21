//! Menus drawn by the shell for the page's current window. Callbacks retain
//! only a weak page handle and expire together with the page's mount.
use crate::sdk::Lifetime;
use gpui_kit::{
    App, Bounds, Context, ElementId, Global, Pixels, Point, SharedString, Window, assets::IconName,
};
use std::rc::Rc;

pub enum MenuPlace {
    Pointer(Point<Pixels>),
    Below(Bounds<Pixels>),
    Dropdown(Bounds<Pixels>),
    /// Two-line items with the right edge fixed to a toolbar trigger.
    DropdownEnd(Bounds<Pixels>),
    /// Roomy one-line items at the pointer, for a list row's right click.
    Panel(Point<Pixels>),
    /// Roomy one-line items with the right edge fixed to a row's "…" button.
    PanelEnd(Bounds<Pixels>),
}

#[derive(Default)]
struct OutlinedTarget(Option<ElementId>);
impl Global for OutlinedTarget {}

/// Use when rendering the button that opened a menu.
pub fn is_outlined(id: &ElementId, cx: &App) -> bool {
    cx.try_global::<OutlinedTarget>()
        .and_then(|target| target.0.as_ref())
        == Some(id)
}

/// Called by the shell as its overlay opens or closes.
pub fn set_outlined(id: Option<ElementId>, cx: &mut App) {
    cx.set_global(OutlinedTarget(id));
}

pub type Action<T> = Rc<dyn Fn(&mut T, &mut Window, &mut Context<T>)>;
pub type Entry<T> = MenuEntry<Action<T>>;
pub type Line<T> = MenuLine<Action<T>>;

pub struct MenuEntry<A> {
    pub label: SharedString,
    pub icon: IconName,
    pub note: Option<SharedString>,
    pub shortcut: Option<&'static str>,
    pub enabled: bool,
    /// Removes or deletes something, drawn in red.
    pub danger: bool,
    pub run: A,
}

impl<T: 'static> Entry<T> {
    pub fn new(
        label: impl Into<SharedString>,
        icon: IconName,
        run: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
    ) -> Self {
        Self {
            label: label.into(),
            icon,
            note: None,
            shortcut: None,
            enabled: true,
            danger: false,
            run: Rc::new(run),
        }
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn note(mut self, note: Option<impl Into<SharedString>>) -> Self {
        self.note = note.map(Into::into);
        self
    }

    pub fn shortcut(mut self, shortcut: Option<&'static str>) -> Self {
        self.shortcut = shortcut;
        self
    }

    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }
}

pub enum MenuLine<A> {
    Item(MenuEntry<A>),
    Rule,
    Heading,
    Caption(SharedString),
}

impl<A> MenuLine<A> {
    fn map_action<B>(self, bind: impl FnOnce(A) -> B) -> MenuLine<B> {
        match self {
            Self::Item(item) => MenuLine::Item(MenuEntry {
                label: item.label,
                icon: item.icon,
                note: item.note,
                shortcut: item.shortcut,
                enabled: item.enabled,
                danger: item.danger,
                run: bind(item.run),
            }),
            Self::Rule => MenuLine::Rule,
            Self::Heading => MenuLine::Heading,
            Self::Caption(text) => MenuLine::Caption(text),
        }
    }
}

type Callback = Box<dyn Fn(&mut Window, &mut App)>;
type Show = dyn Fn(
    Vec<MenuLine<Callback>>,
    &'static str,
    Option<ElementId>,
    MenuPlace,
    &mut Window,
    &mut App,
);

#[derive(Clone)]
pub struct Menu {
    lifetime: Lifetime,
    show: Rc<Show>,
}

impl Menu {
    /// Bind the menu to the host entity without exposing the entity to plugins.
    pub fn new<H: 'static>(
        host: &Context<H>,
        lifetime: Lifetime,
        present: fn(
            &mut H,
            Vec<Line<H>>,
            &'static str,
            Option<ElementId>,
            MenuPlace,
            &mut Window,
            &mut Context<H>,
        ),
    ) -> Self {
        let owner = host.weak_entity();
        let show = move |lines: Vec<MenuLine<Callback>>,
                         title,
                         outline,
                         place,
                         window: &mut Window,
                         cx: &mut App| {
            let _ = owner.update(cx, |host, cx| {
                let bound = lines
                    .into_iter()
                    .map(|line| {
                        line.map_action(|run| -> Action<H> {
                            Rc::new(move |_, window, cx| run(window, cx))
                        })
                    })
                    .collect();
                present(host, bound, title, outline, place, window, cx);
            });
        };
        Self {
            lifetime,
            show: Rc::new(show),
        }
    }

    /// Present the shared menu. Focus begins on the container; keyboard users
    /// must explicitly navigate to an enabled row before Enter can run it.
    pub fn open<T: 'static>(
        &self,
        lines: Vec<Line<T>>,
        title: &'static str,
        outline: Option<ElementId>,
        place: MenuPlace,
        window: &mut Window,
        cx: &mut Context<T>,
    ) {
        if !self.lifetime.is_current() || lines.is_empty() {
            return;
        }
        let page = cx.weak_entity();
        let bound = lines
            .into_iter()
            .map(|line| {
                let page = page.clone();
                let lifetime = self.lifetime.clone();
                line.map_action(move |run| -> Callback {
                    Box::new(move |window, cx| {
                        // The shell closes its menu and restores focus before a
                        // page callback can navigate or present another overlay.
                        let (page, lifetime, run) = (page.clone(), lifetime.clone(), run.clone());
                        window.defer(cx, move |window, cx| {
                            if lifetime.is_current() {
                                let _ = page.update(cx, |view, cx| run(view, window, cx));
                            }
                        });
                    })
                })
            })
            .collect();
        // A menu item can open another menu while the host is still processing
        // the previous selection. Defer the update until that borrow is over.
        let menu = self.clone();
        window.defer(cx, move |window, cx| {
            if menu.lifetime.is_current() && page.upgrade().is_some() {
                (menu.show)(bound, title, outline, place, window, cx);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_binding_preserves_metadata_and_non_action_rows() {
        struct Page;
        let entry = Entry::<Page>::new("Open", IconName::Monitor, |_, _, _| {})
            .enabled(false)
            .note(Some("Unavailable"))
            .shortcut(Some("⌘O"));
        let lines = [
            Line::Caption("Section".into()),
            Line::Rule,
            Line::Item(entry),
        ];
        let [title, rule, row] = lines.map(|l| l.map_action(|_| ()));
        assert!(matches!(title, MenuLine::Caption(text) if text.as_ref() == "Section"));
        assert!(matches!(rule, MenuLine::Rule));
        let MenuLine::Item(row) = row else {
            panic!("lost menu row")
        };
        assert_eq!(&*row.label, "Open");
        assert_eq!(row.note.as_deref(), Some("Unavailable"));
        assert_eq!(row.shortcut, Some("⌘O"));
        assert!(!row.enabled);
        assert!(matches!(row.icon, IconName::Monitor));
    }
}
