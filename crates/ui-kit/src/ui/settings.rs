use gpui_kit::{
    AnyElement, App, ClickEvent, Context, Div, ElementId, Entity, FontWeight, Hsla, IntoElement, Rems,
    RenderOnce, SharedString, Subscription, Window,
    assets::IconName,
    base::{Tab, Tabs, input::InputState},
    component::{
        ActiveTheme, Icon, IndexPath, Sizable, ThemeMode,
        button::{Button, ButtonVariants},
        input::Input,
        searchable_list::{SearchableListItem, SearchableVec},
        select::{Select, SelectEvent, SelectState},
        switch::Switch,
        tooltip::{ManagedTooltipExt, Tooltip},
    },
    div,
    prelude::*,
    px, rems, transparent_black, white,
};

use ui_core::{actions::OpenSettings, navigation::SettingsSection};

use super::Palette;

pub const READING_WIDTH: f32 = 720.;
pub const SECTION_GAP: Rems = rems(28. / 14.);
pub const SECTION_PADDING: f32 = 16.;
pub const LABEL_SIZE: Rems = rems(13. / 14.);
const HELP_SIZE: Rems = rems(12. / 14.);
const HELP_LINE_HEIGHT: Rems = rems(17. / 14.);

pub const CONTROL_HEIGHT: Rems = rems(2.);
pub const CONTROL_RADIUS_PX: f32 = 6.;
pub const CONTROL_RADIUS: Rems = rems(CONTROL_RADIUS_PX / 14.);
pub const SELECT_WIDTH: Rems = rems(11.);

pub fn more_settings(section: SettingsSection, palette: Palette) -> Div {
    div().pt_1().border_t_1().border_color(palette.panel_border()).child(
        more_settings_button(section, format!("更多{}设置", section.label()), palette)
            .w_full()
            .child(div().flex_1())
            .child(div().child("↗")),
    )
}

pub fn more_settings_button(
    section: SettingsSection,
    label: impl Into<SharedString>,
    palette: Palette,
) -> Button {
    super::chip("more-player-settings", label, false, palette).on_click(move |_, window, cx| {
        window.dispatch_action(Box::new(OpenSettings::Section(section)), cx)
    })
}

pub fn control_border(cx: &App) -> Hsla {
    Palette::wallpaper(cx).map_or_else(|| cx.theme().foreground.alpha(0.08), |p| p.panel_border().into())
}

pub fn control_surface(cx: &App) -> Hsla {
    cx.theme().input_surface.unwrap_or(cx.theme().background)
}

pub fn input_surface(cx: &App) -> Hsla {
    let theme = cx.theme();
    if theme.is_dark() && Palette::wallpaper(cx).is_none() {
        theme.sidebar
    } else {
        control_surface(cx)
    }
}

pub fn inset_input(state: &Entity<InputState>, cx: &App) -> Input {
    Input::new(state)
        .h(CONTROL_HEIGHT)
        .bg(input_surface(cx))
        .focus_bordered(true)
        .border_color(control_border(cx))
        .rounded(CONTROL_RADIUS)
}

pub fn settings_switch(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    checked: bool,
    cx: &App,
) -> Switch {
    let theme = cx.theme();
    Switch::new(id)
        .accessibility_label(label)
        .small()
        .when(!Palette::wallpaper(cx).is_some_and(|p| p.follows_wallpaper()), |toggle| {
            toggle.color(theme.background.blend(theme.ring.alpha(0.62)))
        })
        .checked(checked)
}

pub enum Entry {
    Page,
    Disclosure(bool),
}

pub fn disclosure_icon(expanded: bool) -> IconName {
    if expanded {
        IconName::ChevronUp
    } else {
        IconName::ChevronDown
    }
}

pub fn detail_entry(title: &'static str, summary: Div, entry: Entry) -> Button {
    let mut button = Button::new(title)
        .ghost()
        .w_full()
        .h(rems(44. / 14.))
        .px(rems(SECTION_PADDING / 14.))
        .accessibility_label(title);
    let icon = match entry {
        Entry::Page => IconName::ChevronRight,
        Entry::Disclosure(open) => {
            button = button.aria_expanded(open);
            disclosure_icon(open)
        }
    };
    button.child(
        div()
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .debug_selector(move || title.to_owned())
                    .flex_1()
                    .min_w(rems(6.))
                    .truncate()
                    .text_size(LABEL_SIZE)
                    .child(title),
            )
            .child(summary.min_w_0().max_w(rems(16.)))
            .child(Icon::new(icon).size(rems(12. / 14.)).flex_none()),
    )
}

pub fn grouped_controls(fields: impl IntoIterator<Item = (&'static str, AnyElement)>) -> Div {
    row_inset()
        .flex()
        .items_center()
        .flex_wrap()
        .justify_between()
        .gap_3()
        .children(fields.into_iter().map(|(label, control)| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_size(LABEL_SIZE)
                .child(label)
                .child(control)
        }))
}

pub fn child_rows(cx: &App) -> Div {
    div().min_w_0().border_t_1().border_color(control_border(cx))
}

pub fn section(
    title: &'static str,
    aside: Option<AnyElement>,
    rows: impl IntoIterator<Item = impl IntoElement>,
    cx: &App,
) -> Div {
    let heading = hint(title, cx).font_weight(FontWeight::MEDIUM).when(
        Palette::wallpaper(cx).is_some(),
        |heading| {
            heading
                .text_color(cx.theme().foreground)
                .font_weight(FontWeight::SEMIBOLD)
        },
    );
    section_with_heading(heading, aside, Some(rows), cx)
}

pub fn section_with_heading(
    heading: impl IntoElement,
    aside: Option<AnyElement>,
    rows: Option<impl IntoIterator<Item = impl IntoElement>>,
    cx: &App,
) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(rems(8. / 14.))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_x_3()
                .px_1()
                .child(heading)
                .children(aside),
        )
        .children(rows.map(|rows| section_card(rows, cx)))
}

pub fn section_card(rows: impl IntoIterator<Item = impl IntoElement>, cx: &App) -> Div {
    let theme = cx.theme();
    let (surface, edge, divider) = if let Some(palette) = Palette::wallpaper(cx) {
        let alpha = palette.interface_alpha();
        (
            palette.surface_fill().into(),
            white().alpha(alpha * if palette.is_dark() { 0.10 } else { 0.32 }),
            theme.foreground.alpha(alpha * 0.12),
        )
    } else {
        let surface = match theme.mode {
            ThemeMode::Light => white(),
            ThemeMode::Dark => theme.background.blend(white().alpha(0.028)),
        };
        (surface, control_border(cx), control_border(cx))
    };
    div()
        .flex()
        .flex_col()
        .rounded(CONTROL_RADIUS)
        .border_1()
        .border_color(edge)
        .bg(surface)
        .when_some(Palette::wallpaper(cx), |card, palette| {
            card.text_color(gpui_kit::rgb(palette.panel_ink()))
        })
        .children(rows.into_iter().enumerate().map(|(index, row)| {
            div()
                .min_w_0()
                .when(index > 0, |row| row.border_t_1().border_color(divider))
                .child(row)
        }))
}

pub fn row_inset() -> Div {
    div()
        .min_w_0()
        .min_h(rems(44. / 14.))
        .px(rems(SECTION_PADDING / 14.))
        .py(rems(8. / 14.))
}

#[derive(Clone, Copy)]
pub enum RowLayout {
    Inline,
    Editor,
}

pub struct SettingRow {
    title: SharedString,
    leading: Option<AnyElement>,
    status: Option<AnyElement>,
    help: Option<SharedString>,
    control: AnyElement,
    layout: RowLayout,
}

impl SettingRow {
    pub fn new(title: impl Into<SharedString>, control: impl IntoElement) -> Self {
        Self {
            title: title.into(),
            leading: None,
            status: None,
            help: None,
            control: control.into_any_element(),
            layout: RowLayout::Inline,
        }
    }

    pub fn leading(mut self, element: impl IntoElement) -> Self {
        self.leading = Some(element.into_any_element());
        self
    }

    pub fn status(mut self, status: Option<AnyElement>) -> Self {
        self.status = status;
        self
    }

    pub fn help(mut self, text: impl Into<SharedString>) -> Self {
        let text = text.into();
        self.help = (!text.is_empty()).then_some(text);
        self
    }

    pub fn layout(mut self, layout: RowLayout) -> Self {
        self.layout = layout;
        self
    }

    pub fn render(self, cx: &App) -> Div {
        let editor = matches!(self.layout, RowLayout::Editor);
        let label = setting_label(self.title, self.help, cx);
        let label = match self.leading {
            Some(leading) => div()
                .flex()
                .items_center()
                .gap_2()
                .child(leading)
                .child(label)
                .into_any_element(),
            None => label,
        };
        let mut status = self.status.map(|status| hint_style(cx).min_w_0().child(status));
        row_inset()
            .flex()
            .gap_2()
            .items_center()
            .when(!editor, |row| row.flex_wrap())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .min_w_0()
                    .when(editor, |label| {
                        label
                            .self_start()
                            .min_h(CONTROL_HEIGHT)
                            .justify_center()
                            .w(rems(11.))
                            .max_w(gpui_kit::relative(0.38))
                    })
                    .when(!editor, |label| label.flex_1().min_w(rems(9.)).max_w_full())
                    .child(label),
            )
            .child(
                div()
                    .min_w_0()
                    .max_w_full()
                    .when(editor, |control| control.flex_1().flex().flex_col().gap_1())
                    .when(!editor, |control| {
                        control
                            .ml_auto()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_end()
                            .gap_3()
                    })
                    .when(!editor, |row| row.children(status.take()))
                    .child(self.control)
                    .children(status),
            )
    }
}

pub fn setting_label(
    title: impl Into<SharedString>,
    help: Option<SharedString>,
    cx: &App,
) -> AnyElement {
    let title = title.into();
    let text = div()
        .debug_selector(|| title.to_string())
        .text_size(LABEL_SIZE)
        .when(Palette::wallpaper(cx).is_some(), |label| {
            label.font_weight(FontWeight::MEDIUM)
        })
        .line_height(rems(18. / 14.))
        .child(title.clone());
    if let Some(help) = help {
        let foreground = cx.theme().foreground;
        let hint = |help: SharedString| {
            move |window: &mut Window, cx: &mut App| {
                let help = help.clone();
                Tooltip::element(move |_, _| {
                    div().debug_selector(|| help.to_string()).child(help.clone())
                })
                .max_w(window.viewport_size().width - px(32.))
                .build(window, cx)
            }
        };
        div()
            .id(title.clone())
            .group("setting-help")
            .flex()
            .items_center()
            .gap_1()
            .min_w_0()
            .child(text.id("label").min_w_0().managed_tooltip(hint(help.clone())))
            .child(
                div()
                    .id("help")
                    .debug_selector(|| format!("help-{help}"))
                    .flex()
                    .items_center()
                    .h(rems(18. / 14.))
                    .flex_none()
                    .text_color(foreground.alpha(0.4))
                    .group_hover("setting-help", move |style| style.text_color(foreground.alpha(0.8)))
                    .child(Icon::new(IconName::Info).size(rems(12. / 14.)))
                    .managed_tooltip(hint(help)),
            )
            .into_any_element()
    } else {
        text.into_any_element()
    }
}

fn hint_style(cx: &App) -> Div {
    div()
        .text_size(HELP_SIZE)
        .line_height(HELP_LINE_HEIGHT)
        .text_color(cx.theme().muted_foreground)
        .when_some(Palette::wallpaper(cx), |hint, palette| {
            hint.text_color(gpui_kit::rgb(palette.panel_muted()))
                .font_weight(FontWeight::MEDIUM)
        })
}

pub fn hint(text: impl Into<SharedString>, cx: &App) -> Div {
    hint_style(cx).child(text.into())
}

pub fn form_status(changed: bool, error: Option<&str>, saved: &'static str, cx: &App) -> Div {
    if let Some(error) = error {
        hint(error.to_owned(), cx).text_color(cx.theme().danger)
    } else if changed {
        hint("有未保存的更改", cx).text_color(cx.theme().warning)
    } else {
        hint(saved, cx)
    }
}

pub fn segmented_control(
    id: impl Into<ElementId>,
    labels: impl IntoIterator<Item = impl Into<SharedString>>,
    selected: Option<usize>,
    disabled: bool,
    change: impl Fn(&usize, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Div {
    segmented_control_with_clicks(
        id,
        labels.into_iter().map(|label| (label, None)),
        selected,
        disabled,
        move |index, _, window, cx| change(&index, window, cx),
        cx,
    )
}

pub fn segmented_control_with_clicks(
    id: impl Into<ElementId>,
    options: impl IntoIterator<Item = (impl Into<SharedString>, Option<&'static str>)>,
    selected: Option<usize>,
    disabled: bool,
    click: impl Fn(usize, &ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Div {
    let theme = cx.theme();
    let palette = Palette::wallpaper(cx);
    let thumb = palette.and_then(Palette::segment_fill);
    let selected_ink = palette.map_or(theme.ring, |p| gpui_kit::rgb(p.panel_accent()).into());
    let (foreground, muted, raised, hover, ring) = (
        theme.foreground,
        palette.map_or(theme.muted_foreground, |p| gpui_kit::rgb(p.panel_muted()).into()),
        theme.popover.blend(theme.foreground.alpha(0.06)),
        theme.foreground.alpha(0.06),
        theme.ring,
    );
    let click = std::rc::Rc::new(click);
    let options = options.into_iter();
    let tabs = Tabs::new(id)
        .flex()
        .flex_wrap()
        .items_center()
        .max_w_full()
        .gap(px(2.))
        .p(px(2.))
        .rounded(CONTROL_RADIUS)
        .bg(theme.tab_bar_segmented)
        .children(options.enumerate().map(|(index, (label, tooltip))| {
            let label = label.into();
            let click = click.clone();
            Tab::new(("choice", index))
                .accessibility_label(label.clone())
                .selected(selected == Some(index))
                .disabled(disabled)
                .flex()
                .items_center()
                .justify_center()
                .max_w_full()
                .whitespace_nowrap()
                .h(rems(24. / 14.))
                .px_2()
                .text_size(rems(12. / 14.))
                .text_color(muted)
                .rounded(rems(4. / 14.))
                .border_1()
                .border_color(transparent_black())
                .hover(move |tab| tab.bg(hover).text_color(foreground))
                .focus_visible(move |tab| tab.border_color(ring))
                .styles(|styles| {
                    styles
                        .selected(|tab| {
                            let tab = if let Some(fill) = thumb {
                                tab.bg(fill)
                            } else if theme.is_dark() {
                                tab.bg(raised)
                            } else {
                                gpui_kit::component::tab::light_segment_thumb(tab)
                            };
                            tab.text_color(if thumb.is_some() { selected_ink } else { foreground })
                                .font_weight(theme.selected_tab_weight.unwrap_or(FontWeight::MEDIUM))
                        })
                        .disabled(|tab| tab.opacity(0.55))
                })
                .child(div().min_w_0().truncate().child(label))
                .when_some(tooltip, |tab, text| {
                    tab.managed_tooltip(move |window, cx| Tooltip::new(text).m_1().build(window, cx))
                })
                .on_click(move |event, window, cx| click(index, event, window, cx))
        }));
    div().flex().max_w_full().child(tabs)
}

#[derive(Clone, PartialEq, Eq)]
pub struct Choice<T> {
    value: T,
    label: SharedString,
}

impl<T> Choice<T> {
    pub fn new(value: T, label: impl Into<SharedString>) -> Self {
        Self { value, label: label.into() }
    }
}

impl<T: Clone + Eq + 'static> SearchableListItem for Choice<T> {
    type Value = T;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &T {
        &self.value
    }
}

struct Picker<I: SearchableListItem + 'static> {
    items: Vec<I>,
    select: Entity<SelectState<SearchableVec<I>>>,
    _subscription: Subscription,
}

type OnSelect<T> = dyn Fn(T, &mut Window, &mut App);

#[derive(Clone, Copy)]
enum ChoicePresentation {
    Adaptive,
    Searchable(Rems),
    Dropdown(Rems),
}

#[derive(IntoElement)]
pub struct SettingsChoice<I: SearchableListItem + PartialEq + 'static> {
    id: ElementId,
    title: &'static str,
    items: Vec<I>,
    current: I::Value,
    placeholder: SharedString,
    presentation: ChoicePresentation,
    disabled: bool,
    muted: bool,
    change: Box<OnSelect<I::Value>>,
}

pub fn choice<T: Clone + Eq + 'static, V: 'static>(
    id: impl Into<ElementId>,
    title: &'static str,
    options: impl IntoIterator<Item = (T, impl Into<SharedString>)>,
    current: (T, impl Into<SharedString>),
    change: impl Fn(&mut V, T, &mut Window, &mut Context<V>) + 'static,
    cx: &Context<V>,
) -> SettingsChoice<Choice<T>> {
    SettingsChoice::new(
        id,
        title,
        options
            .into_iter()
            .map(|(value, label)| Choice { value, label: label.into() }),
        current,
        change,
        cx,
    )
}

impl<I: SearchableListItem + PartialEq + 'static> SettingsChoice<I>
where
    I::Value: 'static,
{
    pub fn new<V: 'static>(
        id: impl Into<ElementId>,
        title: &'static str,
        items: impl IntoIterator<Item = I>,
        current: (I::Value, impl Into<SharedString>),
        change: impl Fn(&mut V, I::Value, &mut Window, &mut Context<V>) + 'static,
        cx: &Context<V>,
    ) -> Self {
        let view = cx.weak_entity();
        Self {
            id: id.into(),
            title,
            items: items.into_iter().collect(),
            current: current.0,
            placeholder: current.1.into(),
            presentation: ChoicePresentation::Adaptive,
            disabled: false,
            muted: false,
            change: Box::new(move |value, window, cx| {
                let _ = view.update(cx, |view, cx| change(view, value, window, cx));
            }),
        }
    }

    pub fn searchable(mut self, width: Rems) -> Self {
        self.presentation = ChoicePresentation::Searchable(width);
        self
    }

    pub fn dropdown(mut self, width: Rems) -> Self {
        self.presentation = ChoicePresentation::Dropdown(width);
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn muted(mut self, muted: bool) -> Self {
        self.muted = muted;
        self
    }
}

impl<I: SearchableListItem + PartialEq + 'static> RenderOnce for SettingsChoice<I>
where
    I::Value: 'static,
{
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let index = self.items.iter().position(|item| item.value() == &self.current);
        if matches!(self.presentation, ChoicePresentation::Adaptive)
            && (2..=4).contains(&self.items.len())
        {
            let labels = self.items.iter().map(SearchableListItem::title).collect::<Vec<_>>();
            return segmented_control(
                self.id,
                labels,
                index,
                self.disabled,
                move |&position, window, cx| {
                    if Some(position) != index {
                        (self.change)(self.items[position].value().clone(), window, cx);
                    }
                },
                cx,
            )
            .into_any_element();
        }
        let selected = index.map(|index| self.items[index].value());
        let index = index.map(IndexPath::new);
        let searchable = matches!(self.presentation, ChoicePresentation::Searchable(_));
        let width = match self.presentation {
            ChoicePresentation::Adaptive => SELECT_WIDTH,
            ChoicePresentation::Searchable(width) | ChoicePresentation::Dropdown(width) => width,
        };
        let picker = window.use_keyed_state(self.id.clone(), cx, |window, cx| {
            let select = cx.new(|cx| {
                SelectState::new(SearchableVec::new(self.items.clone()), index, window, cx)
                    .searchable(searchable)
            });
            let change = self.change;
            let subscription = window.subscribe(&select, cx, move |_, event, window, cx| {
                if let SelectEvent::Confirm(Some(value)) = event {
                    change(value.clone(), window, cx);
                }
            });
            Picker {
                items: self.items.clone(),
                select,
                _subscription: subscription,
            }
        });
        let select = picker.read(cx).select.clone();
        if picker.read(cx).items != self.items {
            select.update(cx, |select, cx| {
                select.set_items(SearchableVec::new(self.items.clone()), window, cx)
            });
            picker.update(cx, |picker, _| picker.items = self.items.clone());
        }
        if select.read(cx).selected_value() != selected {
            select.update(cx, |select, cx| select.set_selected_value(&self.current, window, cx));
        }
        div()
            .w(width)
            .max_w_full()
            .child(
                Select::new(&select)
                    .id(self.id)
                    .accessibility_label(self.title)
                    .placeholder(self.placeholder)
                    .when(searchable, |select| select.search_placeholder("搜索字体"))
                    .when(self.muted, |select| select.text_color(cx.theme().muted_foreground))
                    .bg(control_surface(cx))
                    .border_color(control_border(cx))
                    .h(CONTROL_HEIGHT)
                    .rounded(CONTROL_RADIUS)
                    .disabled(self.disabled || self.items.len() <= 1)
                    .w_full(),
            )
            .into_any_element()
    }
}

pub fn action_flow() -> Div {
    div().flex().flex_wrap().items_center().gap_2()
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::*;
    use gpui_kit::{Modifiers, TestAppContext, TestDispatcher, component::Root, point};
    use std::time::Duration;

    struct Rows;

    impl Render for Rows {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let control = || div().size(CONTROL_HEIGHT);
            div()
                .w(px(600.))
                .child(
                    SettingRow::new(
                        "标题关键词",
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .w_full()
                                    .h(CONTROL_HEIGHT)
                                    .debug_selector(|| "keyword-input".into()),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .h(CONTROL_HEIGHT)
                                    .debug_selector(|| "keyword-tags".into()),
                            ),
                    )
                    .layout(RowLayout::Editor)
                    .render(cx),
                )
                .child(
                    SettingRow::new(
                        "服务器地址",
                        div().w_full().h(CONTROL_HEIGHT).debug_selector(|| "address".into()),
                    )
                    .help("HTTPS")
                    .layout(RowLayout::Editor)
                    .render(cx),
                )
                .child(
                    SettingRow::new(
                        "私人用户 ID",
                        div().w_full().h(CONTROL_HEIGHT).debug_selector(|| "user-id".into()),
                    )
                    .layout(RowLayout::Editor)
                    .render(cx),
                )
                .child(
                    SettingRow::new(
                        "最短片段时长",
                        div()
                            .w_full()
                            .h(CONTROL_HEIGHT)
                            .debug_selector(|| "compact-control".into()),
                    )
                    .help("秒")
                    .layout(RowLayout::Editor)
                    .render(cx)
                    .w(px(350.)),
                )
                .child(
                    SettingRow::new("普通设置", control())
                        .render(cx)
                        .debug_selector(|| "plain".into()),
                )
                .child(
                    SettingRow::new("设置标题", control().debug_selector(|| "control".into()))
                        .help("设置说明")
                        .status(Some(
                            div()
                                .debug_selector(|| "status".into())
                                .child("当前状态")
                                .into_any_element(),
                        ))
                        .render(cx)
                        .debug_selector(|| "with-help".into()),
                )
        }
    }

    #[test]
    fn editor_rows_keep_aligned_controls_beside_labels() {
        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(gpui_kit::init);
        let rows = app.update(|cx| cx.new(|_| Rows));
        let (_, cx) = app.add_window_view(|window, cx| Root::new(rows, window, cx));
        cx.run_until_parked();
        let address = cx.debug_bounds("address").unwrap();
        let user = cx.debug_bounds("user-id").unwrap();
        let keywords = cx.debug_bounds("keyword-input").unwrap();
        let tags = cx.debug_bounds("keyword-tags").unwrap();
        assert_eq!(keywords.left(), user.left());
        assert_eq!(keywords.right(), user.right());
        assert!(tags.top() > keywords.bottom());
        assert_eq!(address.left(), user.left());
        assert_eq!(address.right(), user.right());
        for (title, control) in [
            ("标题关键词", keywords),
            ("服务器地址", address),
            ("最短片段时长", cx.debug_bounds("compact-control").unwrap()),
        ] {
            let label = cx.debug_bounds(title).unwrap();
            assert!(label.right() < control.left());
            assert!((label.center().y - control.center().y).abs() <= px(1.));
            assert!(control.size.width > px(150.));
        }
    }

    #[test]
    fn help_covers_title_and_badge_while_status_stays_by_control() {
        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(gpui_kit::init);
        let rows = app.update(|cx| cx.new(|_| Rows));
        let executor = app.executor();
        let (_, cx) = app.add_window_view(|window, cx| Root::new(rows, window, cx));
        cx.run_until_parked();
        let plain = cx.debug_bounds("plain").unwrap();
        let row = cx.debug_bounds("with-help").unwrap();
        let label = cx.debug_bounds("设置标题").unwrap();
        let status = cx.debug_bounds("status").unwrap();
        let control = cx.debug_bounds("control").unwrap();
        assert_eq!(plain.size.height, row.size.height);
        assert!(label.right() < row.center().x);
        let icon = cx.debug_bounds("help-设置说明").unwrap();
        assert!((label.center().y - icon.center().y).abs() <= px(0.5));
        assert!((status.center().y - control.center().y).abs() <= px(0.5));
        assert!(status.right() < control.left() && status.right() > control.left() - px(20.));
        for target in [
            label.center(),
            point(label.right() - px(4.), label.top() + px(4.)),
            icon.center(),
        ] {
            for (position, visible) in [(row.center(), false), (target, true)] {
                cx.simulate_mouse_move(position, None, Modifiers::default());
                cx.run_until_parked();
                executor.advance_clock(Duration::from_secs(1));
                cx.run_until_parked();
                assert_eq!(cx.debug_bounds("设置说明").is_some(), visible);
            }
        }
    }
}
