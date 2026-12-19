use chrono::{Local, NaiveDate};

use gpui_kit::{
    Anchor, App, Context, Entity, Rems, Subscription, Window,
    component::{
        Sizable,
        calendar::Date,
        date_picker::{DatePicker, DatePickerEvent, DatePickerState},
        menu::{DropdownMenu, PopupMenuItem},
    },
    div,
    prelude::*,
    px, rems,
};

use app_core::search::UserSort as UserSortOrder;
use app_core::search::{
    ArticleRegion, Category, ContentSort, Filters, PublishedRange, UserKind, VideoDuration, VideoRegion,
};

use ui_kit::ui::browse::{FilterBar, FilterSelection, filter_select, reset_filters, sort_select};

use super::SearchView;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
    Default,
    Sort(ContentSort),
    Duration(VideoDuration),
    VideoZone(VideoRegion),
    Recent(u64),
    DateRange,
    UserType(UserKind),
    UserSort(UserSortOrder),
    ArticleZone(ArticleRegion),
}

type Choices = &'static [(&'static str, Choice)];
use Choice::*;

#[derive(Clone, Copy)]
enum Control {
    Filter(&'static str),
    Sort,
}

const FILTERS: &[(Category, Control, Choices)] = &[
    (
        Category::All,
        Control::Sort,
        &[
            ("默认排序", Default),
            ("播放量", Sort(ContentSort::Views)),
            ("发布时间", Sort(ContentSort::Published)),
            ("弹幕量", Sort(ContentSort::Danmaku)),
            ("收藏量", Sort(ContentSort::Favorites)),
            ("评论量", Sort(ContentSort::Comments)),
        ],
    ),
    (
        Category::All,
        Control::Filter("视频时长"),
        &[
            ("全部时长", Default),
            ("0–10 分钟", Duration(VideoDuration::UnderTenMinutes)),
            ("10–30 分钟", Duration(VideoDuration::TenToThirtyMinutes)),
            ("30–60 分钟", Duration(VideoDuration::ThirtyToSixtyMinutes)),
            ("60 分钟以上", Duration(VideoDuration::OverSixtyMinutes)),
        ],
    ),
    (
        Category::All,
        Control::Filter("视频分区"),
        &[
            ("全部分区", Default),
            ("动画", VideoZone(VideoRegion::Animation)),
            ("番剧", VideoZone(VideoRegion::Bangumi)),
            ("国创", VideoZone(VideoRegion::ChineseAnimation)),
            ("音乐", VideoZone(VideoRegion::Music)),
            ("舞蹈", VideoZone(VideoRegion::Dance)),
            ("游戏", VideoZone(VideoRegion::Games)),
            ("知识", VideoZone(VideoRegion::Knowledge)),
            ("科技", VideoZone(VideoRegion::Technology)),
            ("运动", VideoZone(VideoRegion::Sports)),
            ("汽车", VideoZone(VideoRegion::Cars)),
            ("生活", VideoZone(VideoRegion::Life)),
            ("美食", VideoZone(VideoRegion::Food)),
            ("动物", VideoZone(VideoRegion::Animals)),
            ("鬼畜", VideoZone(VideoRegion::Kichiku)),
            ("时尚", VideoZone(VideoRegion::Fashion)),
            ("资讯", VideoZone(VideoRegion::News)),
            ("娱乐", VideoZone(VideoRegion::Entertainment)),
            ("影视", VideoZone(VideoRegion::Film)),
            ("纪录片", VideoZone(VideoRegion::Documentaries)),
            ("电影", VideoZone(VideoRegion::Movies)),
            ("电视剧", VideoZone(VideoRegion::Series)),
        ],
    ),
    (
        Category::All,
        Control::Filter("发布时间"),
        &[
            ("全部日期", Default),
            ("最近一天", Recent(1)),
            ("最近一周", Recent(7)),
            ("最近半年", Recent(180)),
            ("自定义日期", DateRange),
        ],
    ),
    (
        Category::User,
        Control::Filter("用户类型"),
        &[
            ("全部用户", Default),
            ("UP 主", UserType(UserKind::Creator)),
            ("普通用户", UserType(UserKind::Regular)),
            ("认证用户", UserType(UserKind::Verified)),
        ],
    ),
    (
        Category::User,
        Control::Sort,
        &[
            ("默认排序", Default),
            ("粉丝数从高到低", UserSort(UserSortOrder::MostFollowers)),
            ("粉丝数从低到高", UserSort(UserSortOrder::FewestFollowers)),
            ("等级从高到低", UserSort(UserSortOrder::HighestLevel)),
            ("等级从低到高", UserSort(UserSortOrder::LowestLevel)),
        ],
    ),
    (
        Category::Article,
        Control::Filter("专栏分区"),
        &[
            ("全部分区", Default),
            ("动画", ArticleZone(ArticleRegion::Animation)),
            ("游戏", ArticleZone(ArticleRegion::Games)),
            ("影视", ArticleZone(ArticleRegion::Film)),
            ("生活", ArticleZone(ArticleRegion::Life)),
            ("兴趣", ArticleZone(ArticleRegion::Interests)),
            ("轻小说", ArticleZone(ArticleRegion::LightNovels)),
            ("科技", ArticleZone(ArticleRegion::Technology)),
            ("笔记", ArticleZone(ArticleRegion::Notes)),
        ],
    ),
    (
        Category::Article,
        Control::Sort,
        &[
            ("综合排序", Default),
            ("最新发布", Sort(ContentSort::Published)),
            ("最多点击", Sort(ContentSort::Views)),
            ("最多喜欢", Sort(ContentSort::Likes)),
            ("最多评论", Sort(ContentSort::Comments)),
        ],
    ),
];

pub(super) struct SearchFilters {
    selected: [Choice; FILTERS.len()],
    dates: Entity<DatePickerState>,
    _dates_subscription: Subscription,
}

#[derive(Clone)]
pub(super) struct FilterVisit {
    selected: [Choice; FILTERS.len()],
    dates: Date,
}

impl SearchFilters {
    pub(super) const TAB_WIDTH: Rems = rems(22.);
    const DATE_WIDTH: Rems = rems(14.);

    pub(super) fn visit(&self, cx: &App) -> FilterVisit {
        FilterVisit {
            selected: self.selected,
            dates: self.dates.read(cx).date(),
        }
    }

    pub(super) fn restore(&mut self, visit: FilterVisit, window: &mut Window, cx: &mut App) {
        self.selected = visit.selected;
        self.dates
            .update(cx, |dates, cx| dates.set_date(visit.dates, window, cx));
    }

    pub(super) fn new(window: &mut Window, cx: &mut Context<SearchView>) -> Self {
        let dates = cx.new(|cx| DatePickerState::range(window, cx));
        let dates_subscription =
            cx.subscribe_in(&dates, window, |view, _, DatePickerEvent::Change(date), _, cx| {
                if date.start().is_none() && date.end().is_none() {
                    for choice in &mut view.filters.selected {
                        if *choice == DateRange {
                            *choice = Default;
                        }
                    }
                }
                view.reload_results(cx);
            });
        Self {
            selected: [Default; FILTERS.len()],
            dates,
            _dates_subscription: dates_subscription,
        }
    }

    pub(super) fn available(category: Category) -> bool {
        FILTERS.iter().any(|(group, _, _)| *group == category)
    }

    fn has_changes(&self, category: Category) -> bool {
        FILTERS
            .iter()
            .zip(self.selected)
            .any(|((group, _, _), choice)| *group == category && choice != Default)
    }

    pub(super) fn inline_width(&self, category: Category) -> Rems {
        let controls = match category {
            Category::All => 28.,
            Category::User => 19.,
            Category::Article => 16.,
            _ => 0.,
        };
        let reset = if self.has_changes(category) { 4. } else { 0. };
        let date = if category == Category::All && self.selected.contains(&DateRange) {
            Self::DATE_WIDTH + rems(0.5)
        } else {
            rems(0.)
        };
        Self::TAB_WIDTH + rems(controls + reset) + date
    }

    fn reset(&mut self, category: Category, window: &mut Window, cx: &mut App) {
        for ((group, _, choices), choice) in FILTERS.iter().zip(&mut self.selected) {
            if *group == category {
                *choice = Default;
                if choices.iter().any(|(_, option)| *option == DateRange) {
                    self.dates.update(cx, |dates, cx| {
                        dates.set_date(Date::Range(None, None), window, cx);
                    });
                }
            }
        }
    }

    pub(super) fn read(&self, category: Category, cx: &App) -> Result<Filters, &'static str> {
        let mut filters = Filters::default();
        for ((group, _, _), choice) in FILTERS.iter().zip(self.selected) {
            if *group != category {
                continue;
            }
            match choice {
                Default => {}
                Sort(order) => filters.order = Some(order),
                Duration(duration) => filters.duration = Some(duration),
                VideoZone(zone) => filters.video_region = Some(zone),
                Recent(days) => {
                    filters.published = Some(
                        PublishedRange::recent_local_days(Local::now(), days).ok_or("系统日期无效。")?,
                    );
                }
                DateRange => {
                    filters.published = Some(self.date_range(cx).ok_or("请选择完整的日期区间。")?);
                }
                UserSort(order) => filters.user_sort = Some(order),
                UserType(kind) => filters.user_kind = Some(kind),
                ArticleZone(zone) => filters.article_region = Some(zone),
            }
        }
        Ok(filters)
    }

    fn date_range(&self, cx: &App) -> Option<PublishedRange> {
        let dates = self.dates.read(cx).date();
        let start = dates.start()?;
        let end = dates.end()?;
        let start = NaiveDate::from_ymd_opt(
            start.year().into(),
            start.month().try_into().ok()?,
            start.day().try_into().ok()?,
        )?;
        let end = NaiveDate::from_ymd_opt(
            end.year().into(),
            end.month().try_into().ok()?,
            end.day().try_into().ok()?,
        )?;
        PublishedRange::for_local_dates(start, end, &Local)
    }

    pub(super) fn render(
        &self,
        category: Category,
        palette: ui_kit::ui::Palette,
        cx: &Context<SearchView>,
    ) -> FilterBar {
        let mut row = FilterBar::wrapping();
        let mut sort = None;
        for (index, &(group, control, choices)) in FILTERS.iter().enumerate() {
            if group != category {
                continue;
            }
            let selected = self.selected[index];
            let selection = FilterSelection::ValueOnly {
                placeholder: choices[0].0,
                selected: choices.iter().find_map(|&(title, choice)| {
                    (choice != Default && choice == selected).then_some(title)
                }),
            };
            let id = ("search-filter", index);
            let button = match control {
                Control::Filter(label) => filter_select(id, selection, palette, cx)
                    .accessibility_label(format!("{label} · {}", selection.label())),
                Control::Sort => sort_select(id, &selection.label(), palette, cx),
            };
            let anchor = Anchor::TopCenter;
            let view = cx.weak_entity();
            let button = button.dropdown_menu_with_anchor(anchor, move |mut menu, _, _| {
                menu = menu.scrollable(true).max_h(px(288.));
                for &(title, choice) in choices {
                    let view = view.clone();
                    menu = menu.item(PopupMenuItem::new(title).checked(choice == selected).on_click(
                        move |_, _, cx| {
                            let _ = view.update(cx, |view, cx| {
                                if view.category == group && view.filters.selected[index] != choice {
                                    view.filters.selected[index] = choice;
                                    view.reload_results(cx);
                                }
                            });
                        },
                    ));
                }
                menu
            });
            match control {
                Control::Filter(_) => row = row.filter(button),
                Control::Sort => sort = Some(button),
            }
            if selected == DateRange {
                row = row.filter(
                    DatePicker::new(&self.dates)
                        .small()
                        .w(Self::DATE_WIDTH)
                        .max_w_full()
                        .placeholder("选择日期区间")
                        .cleanable(true),
                );
            }
        }
        let reset = self.has_changes(category).then(|| {
            reset_filters("reset-search-filters", palette, cx).on_click(cx.listener(
                move |view, _, window, cx| {
                    view.filters.reset(category, window, cx);
                    view.reload_results(cx);
                },
            ))
        });
        row.actions(sort.map(|sort| {
            div()
                .ml_auto()
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .children(reset)
                .child(sort)
        }))
    }
}
