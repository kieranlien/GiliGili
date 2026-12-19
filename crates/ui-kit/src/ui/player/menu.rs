use std::{rc::Rc, time::Duration};

use gpui_kit::{
    Anchor, Context, Div, ElementId, Stateful, Task, Window,
    component::{button::Button, popover::Popover},
    div,
    prelude::*,
    px,
};

const MENU_DISMISS_DELAY: Duration = Duration::from_millis(250);

pub trait MenuPanel: Copy + Eq {
    fn trigger(self) -> Self;
}

#[derive(Clone, Copy)]
pub enum HoverScope {
    Panel,
    Trigger,
}

pub struct HoverTarget<P> {
    pub panel: P,
    pub scope: HoverScope,
    pub locked: bool,
}

pub struct MenuOpened<P> {
    pub previous: Option<P>,
}

pub struct ControlMenu<P> {
    active: Option<P>,
    hover: Option<MenuHover>,
}

impl<P> Default for ControlMenu<P> {
    fn default() -> Self {
        Self { active: None, hover: None }
    }
}

impl<P: MenuPanel> ControlMenu<P> {
    pub fn active(&self) -> Option<P> {
        self.active
    }

    pub fn is_open_for(&self, panel: P) -> bool {
        self.active.map(MenuPanel::trigger) == Some(panel)
    }

    pub fn replace_content(&mut self, panel: P) {
        self.active = Some(panel);
    }

    pub fn open(&mut self, panel: P) -> Option<P> {
        if self.active == Some(panel) {
            return None;
        }
        self.hover = None;
        self.active.replace(panel)
    }

    pub fn close(&mut self) -> Option<P> {
        self.hover = None;
        self.active.take()
    }

    fn matches(&self, panel: P, scope: HoverScope) -> bool {
        match scope {
            HoverScope::Panel => self.active == Some(panel),
            HoverScope::Trigger => self.is_open_for(panel),
        }
    }

    pub fn popover(&self, id: &'static str, panel: P, trigger: Button) -> Popover {
        let open = self.is_open_for(panel);
        Popover::new(id)
            .anchor(Anchor::BottomCenter)
            .offset(px(6.))
            .open(open)
            .trigger(trigger.aria_expanded(open))
    }

    pub fn hover<T: 'static>(
        &mut self,
        target: HoverTarget<P>,
        event: MenuEvent,
        window: &Window,
        cx: &mut Context<T>,
        dismiss: fn(&mut T, &mut Window, &mut Context<T>),
    ) -> Option<MenuOpened<P>> {
        if window.last_input_was_touch() {
            self.hover = None;
            return None;
        }
        if event == MenuEvent::Trigger(true)
            && !self.is_open_for(target.panel)
            && window.is_window_active()
            && !target.locked
            && !ui_core::shortcuts::has_context(window, "Input")
            && (self.active.is_some() || !super::input::editing_input(window))
        {
            let previous = self.active.replace(target.panel);
            self.hover = Some(MenuHover { pointer: MenuPointer::Inside(MenuRegion::Trigger) });
            return Some(MenuOpened { previous });
        }
        if self.matches(target.panel, target.scope) {
            MenuHover::update(&mut self.hover, event, window, cx, dismiss);
        }
        None
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MenuEvent {
    Trigger(bool),
    Content(bool),
    Press,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MenuRegion {
    Trigger,
    Content,
}

enum MenuPointer {
    Inside(MenuRegion),
    Leaving { _task: Task<()> },
}

struct MenuHover {
    pointer: MenuPointer,
}

impl MenuHover {
    fn update<T: 'static>(
        state: &mut Option<Self>,
        event: MenuEvent,
        window: &Window,
        cx: &mut Context<T>,
        dismiss: fn(&mut T, &mut Window, &mut Context<T>),
    ) {
        let (region, hovered) = match event {
            MenuEvent::Trigger(hovered) => (MenuRegion::Trigger, hovered),
            MenuEvent::Content(hovered) => (MenuRegion::Content, hovered),
            MenuEvent::Press => {
                state.take();
                return;
            }
        };
        let Some(hover) = state else {
            return;
        };
        if hovered {
            hover.pointer = MenuPointer::Inside(region);
        } else if matches!(hover.pointer, MenuPointer::Inside(current) if current == region) {
            hover.pointer = MenuPointer::Leaving {
                _task: cx.spawn_in(window, async move |view, cx| {
                    cx.background_executor().timer(MENU_DISMISS_DELAY).await;
                    let _ = view.update_in(cx, |view, window, cx| {
                        if !ui_core::shortcuts::has_context(window, "Input") {
                            dismiss(view, window, cx);
                        }
                    });
                }),
            };
        }
    }
}

pub enum MenuActivation<F> {
    Click,
    Hover(F),
}

pub fn render_popover<T: 'static>(
    id: &'static str,
    popover: Popover,
    content: Option<impl IntoElement>,
    activation: MenuActivation<impl Fn(&mut T, &MenuEvent, &mut Window, &mut Context<T>) + 'static>,
    cx: &Context<T>,
) -> Stateful<Div> {
    let container = div()
        .id((ElementId::from("control-menu"), id))
        .key_context(super::input::CONTROL_POPOVER);
    let on_event = match activation {
        MenuActivation::Click => {
            return container
                .child(popover.children(
                    content.map(|content| div().id("control-popover-content").child(content)),
                ));
        }
        MenuActivation::Hover(on_event) => Rc::new(cx.listener(on_event)),
    };
    let content = content.map(|content| {
        let on_hover = on_event.clone();
        let on_press = on_event.clone();
        div()
            .id("control-popover-content")
            .p_3()
            .on_hover(move |hovered, window, cx| {
                on_hover(&MenuEvent::Content(*hovered), window, cx);
            })
            .capture_any_mouse_down(move |_, window, cx| on_press(&MenuEvent::Press, window, cx))
            .child(content)
    });
    container
        .on_hover(move |hovered, window, cx| on_event(&MenuEvent::Trigger(*hovered), window, cx))
        .child(popover.p_0().children(content))
}
