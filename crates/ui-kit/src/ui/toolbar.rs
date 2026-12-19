use std::rc::Rc;

use gpui_kit::{
    Anchor, AnyElement, App, BoxShadow, ClickEvent, Context, ElementId, Window,
    assets::IconName,
    base::Tab,
    component::{
        Icon, Sizable, Size,
        button::{Button, ButtonVariants},
        menu::{DropdownMenu, PopupMenu, PopupMenuItem},
    },
    div, point,
    prelude::*,
    px, rgb,
};

use super::Palette;

pub const TOOLBAR_BUTTON: f32 = 32.;

pub fn icon_button(id: impl Into<ElementId>, icon: IconName, label: &'static str, size: f32) -> Button {
    Button::new(id)
        .ghost()
        .with_size(Size::Size(px(size)))
        .icon(Icon::new(icon).size(px(size * 0.5)))
        .tooltip(label)
        .accessibility_label(label)
}

pub fn hinted_icon_button(
    id: impl Into<ElementId>,
    icon: IconName,
    label: &'static str,
    hint: Option<gpui_kit::SharedString>,
    cx: &App,
) -> Button {
    match hint {
        Some(key) => Button::new(id)
            .ghost()
            .tooltip(label)
            .accessibility_label(label)
            .child(super::keycaps::hint_cap(key, 1., cx)),
        None => icon_button(id, icon, label, TOOLBAR_BUTTON),
    }
}

type BuildMenu = Box<dyn Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;

pub struct ToolbarButton {
    button: Button,
    width: f32,
    label: Option<&'static str>,
    menu: Option<BuildMenu>,
}

impl ToolbarButton {
    pub fn labeled(button: Button, label: &'static str, width: f32) -> Self {
        Self { button, width, label: Some(label), menu: None }
    }

    pub fn menu(
        mut self,
        build: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
    ) -> Self {
        self.menu = Some(Box::new(build));
        self
    }

    pub fn icon(button: Button) -> Self {
        Self {
            button,
            width: TOOLBAR_BUTTON,
            label: None,
            menu: None,
        }
    }

    pub fn width(&self) -> f32 {
        self.width
    }

    pub fn label(&self) -> Option<&'static str> {
        self.label
    }

    pub fn render(self, scale: f32) -> AnyElement {
        let button = self
            .button
            .with_size(Size::Size(px(TOOLBAR_BUTTON * 2. / 3. * scale)))
            .w(px(self.width * scale))
            .h(px(TOOLBAR_BUTTON * scale))
            .px(px(if self.label.is_some() { 8. * scale } else { 0. }))
            .flex_none()
            .when_some(self.label, |button, label| {
                button.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6. * scale))
                        .text_size(px(13. * scale))
                        .whitespace_nowrap()
                        .child(label)
                        .children(
                            self.menu
                                .is_some()
                                .then(|| Icon::new(IconName::ChevronDown).size(px(12. * scale))),
                        ),
                )
            });
        match self.menu {
            Some(build) => button
                .dropdown_menu_with_anchor(Anchor::TopCenter, build)
                .into_any_element(),
            None => button.into_any_element(),
        }
    }
}

type SelectTab = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

pub struct ToolbarTab {
    label: &'static str,
    selected: bool,
    select: SelectTab,
}

impl ToolbarTab {
    pub fn new(
        label: &'static str,
        selected: bool,
        select: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self { label, selected, select: Rc::new(select) }
    }

    pub fn is_selected(&self) -> bool {
        self.selected
    }

    pub fn defer_select(&self, window: &mut Window, cx: &mut App) {
        let select = self.select.clone();
        window.defer(cx, move |window, cx| select(&ClickEvent::default(), window, cx));
    }

    pub fn width(&self) -> f32 {
        14. * self.label.chars().count() as f32 + 18.
    }

    pub fn segment(self, scale: f32, palette: Palette) -> Tab {
        let width = self.width();
        let Self { label, selected, select } = self;
        let ring = rgb(palette.focus_ring()).into();
        Tab::new(label)
            .selected(selected)
            .accessibility_label(label)
            .rounded(px(6. * scale))
            .w(px(width * scale))
            .h(px(28. * scale))
            .text_size(px(13. * scale))
            .text_color(rgb(palette.muted))
            .styles(|styles| {
                styles.selected(|tab| {
                    tab.bg(palette.selection_fill())
                        .text_color(rgb(palette.chrome_accent()))
                        .font_weight(palette.title_weight())
                })
            })
            .hover(move |tab| {
                if selected {
                    tab
                } else {
                    tab.text_color(rgb(palette.ink)).bg(palette.hover_fill())
                }
            })
            .active(move |tab| tab.bg(palette.pressed_fill()))
            .focus_visible(move |tab| {
                tab.shadow(vec![BoxShadow {
                    color: ring,
                    offset: point(px(0.), px(0.)),
                    blur_radius: px(0.),
                    spread_radius: px(2.),
                    inset: true,
                }])
            })
            .whitespace_nowrap()
            .child(label)
            .on_click(move |event, window, cx| select(event, window, cx))
    }
}

pub fn toolbar_tabs_menu(
    id: &'static str,
    tabs: Vec<ToolbarTab>,
    tooltip: &'static str,
    width: f32,
) -> ToolbarButton {
    let label = tabs.iter().find(|tab| tab.selected).unwrap_or(&tabs[0]).label;
    ToolbarButton::labeled(
        Button::new(id)
            .ghost()
            .tooltip(tooltip)
            .accessibility_label(format!("{tooltip}，当前{label}")),
        label,
        width,
    )
    .menu(move |mut menu, _, _| {
        for tab in &tabs {
            let select = tab.select.clone();
            menu = menu.item(
                PopupMenuItem::new(tab.label)
                    .checked(tab.selected)
                    .on_click(move |event, window, cx| select(event, window, cx)),
            );
        }
        menu
    })
}
