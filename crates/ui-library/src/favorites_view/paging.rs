use super::*;
use app_core::favorites::FavoriteEntry;

#[derive(Default)]
pub(super) enum Append {
    Ready(NonZeroU64),
    Loading {
        _task: Task<()>,
    },
    Failed {
        page: NonZeroU64,
        error: RequestError,
    },
    #[default]
    Finished,
}

impl Append {
    fn after(page: NonZeroU64, more: bool, reverse: bool) -> Self {
        let next = if reverse {
            NonZeroU64::new(page.get() - 1)
        } else {
            page.checked_add(1).filter(|_| more)
        };
        next.map_or(Self::Finished, Self::Ready)
    }
}

#[derive(Default)]
pub(super) struct Resources {
    pub(super) items: Vec<FavoriteResource>,
    pub(super) positions: HashMap<ResourceId, usize>,
    pub(super) next: Append,
}

impl Resources {
    fn extend(&mut self, items: Vec<FavoriteResource>) {
        for item in items {
            if let Some(id) = item.id {
                let std::collections::hash_map::Entry::Vacant(position) = self.positions.entry(id)
                else {
                    continue;
                };
                position.insert(self.items.len());
            }
            self.items.push(item);
        }
    }
}

pub(super) enum Page {
    Guest,
    Resources(Resources),
    Entries { items: Vec<FavoriteEntry>, next: Append },
}

impl Page {
    pub(super) fn category(
        api: &Application,
        account: &VideoAccount<'_>,
        category: FavoriteCategory,
        page: NonZeroU64,
    ) -> Result<Self, RequestError> {
        let result = api.favorite_categories().favorite_entries(
            category,
            page.get(),
            account.mid,
            account.cookie,
            account.csrf,
        )?;
        let next = Append::after(page, result.has_more && !result.items.is_empty(), false);
        Ok(Self::Entries { items: result.items, next })
    }

    pub(super) fn next(&self) -> &Append {
        match self {
            Self::Resources(resources) => &resources.next,
            Self::Entries { next, .. } => next,
            Self::Guest => &Append::Finished,
        }
    }

    fn set_next(&mut self, state: Append) {
        match self {
            Self::Resources(resources) => resources.next = state,
            Self::Entries { next, .. } => *next = state,
            Self::Guest => {}
        }
    }

    fn extend(&mut self, batch: Self) {
        match (self, batch) {
            (Self::Resources(resources), Self::Resources(batch)) => {
                let before = resources.items.len();
                let filtered = batch.items.is_empty();
                resources.extend(batch.items);
                resources.next = if !filtered && before == resources.items.len() {
                    Append::Finished
                } else {
                    batch.next
                };
            }
            (Self::Entries { items, next }, Self::Entries { items: more, next: after }) => {
                if items.len() >= more.len()
                    && items[items.len() - more.len()..]
                        .iter()
                        .zip(&more)
                        .all(|(a, b)| a.link.is_some() && a.title == b.title && a.link == b.link)
                {
                    *next = Append::Finished;
                } else {
                    items.extend(more);
                    *next = after;
                }
            }
            _ => unreachable!(),
        }
    }
}

impl Source {
    pub(super) fn resources(
        &self,
        api: &Application,
        page: Option<NonZeroU64>,
        reverse: bool,
        cookie: Option<&HeaderValue>,
    ) -> Result<(Resources, Option<Folder>), RequestError> {
        self.resource_batch(page, reverse, |page| self.fetch(api, page, cookie))
    }

    fn resource_batch(
        &self,
        page: Option<NonZeroU64>,
        reverse: bool,
        fetch: impl Fn(u64) -> Result<FavoritePage, RequestError>,
    ) -> Result<(Resources, Option<Folder>), RequestError> {
        let (number, data) = match page {
            None if reverse => self.fetch_end(fetch)?,
            _ => {
                let number = page.unwrap_or(NonZeroU64::MIN).get();
                (number, fetch(number)?)
            }
        };
        let number =
            NonZeroU64::new(number).ok_or_else(|| RequestError::Retryable("无效的收藏页码".into()))?;
        let mut data = if page.is_some() {
            data.page(number.get())
        } else {
            data
        };
        let next = if data.complete() || data.items.is_empty() {
            Append::Finished
        } else {
            Append::after(number, data.has_more, reverse)
        };
        self.filter_season(&mut data.items);
        if reverse {
            data.items.reverse();
        }
        let mut resources = Resources { next, ..Default::default() };
        resources.extend(data.items);
        Ok((resources, data.info))
    }
}

impl FavoritesView {
    pub(super) fn load_folder_head(
        &mut self,
        id: NonZeroU64,
        identity: Arc<VideoIdentity>,
        mode: LoadMode,
        background: bool,
        cx: &mut Context<Self>,
    ) {
        let api = ui_core::services::application(cx);
        let revision = self.revision;
        self.content_revision = api.favorites_revision();
        let reader = identity.clone();
        let task = cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn_read(Priority::page(background), async move {
                    api.favorite_folder_head(&reader.account(), id, mode)
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                if revision != AccountChanges::revision(cx, Purpose::Main) {
                    view.refresh_account(cx);
                    return;
                }
                view.page_refresh = None;
                if background
                    && (view.batch_selection.is_some()
                        || view.panel.is_some()
                        || view.work.is_some()
                        || view.scroll.offset().y != gpui_kit::Pixels::ZERO)
                {
                    return;
                }
                match result {
                    Ok((page, stale)) => {
                        if let Some(directory) = &mut view.directory {
                            directory.loaded = Some(std::time::Instant::now());
                            if let Some((folder, offset)) = directory.restore_offset.take()
                                && folder == id
                            {
                                view.scroll
                                    .set_offset(gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(offset)));
                            }
                        }
                        let next = Append::after(
                            NonZeroU64::MIN,
                            !page.complete && page.has_more && !page.items.is_empty(),
                            false,
                        );
                        let mut resources = Resources { next, ..Default::default() };
                        resources.extend(page.items);
                        view.details = CollectionDetails { info: page.info, subscribed: None };
                        view.data = Read::Ready(Page::Resources(resources));
                        if stale {
                            view.load_folder_head(id, identity, LoadMode::Refresh, true, cx);
                        }
                    }
                    Err(RequestError::Network(_) | RequestError::Retryable(_)) if background => {
                        cx.emit(FavoritesEvent::RefreshFailed("刷新失败，已保留上次的收藏"));
                    }
                    Err(error) => view.data = Read::Failed(error),
                }
                cx.notify();
            });
        });
        if background {
            self.page_refresh = Some(task);
        } else {
            self.data = Read::Loading { _task: task };
        }
        cx.notify();
    }

    pub(super) fn append(&mut self, number: NonZeroU64, cx: &mut Context<Self>) {
        if self.panel.is_some() || self.busy() || self.refresh_account(cx) {
            return;
        }
        let source = self.source();
        let category = self.tab.category(self.follow, self.notes);
        let reverse = self.reversed();
        let Read::Ready(data) = &mut self.data else { return };
        if !matches!(data.next(), Append::Ready(page) | Append::Failed { page, .. } if *page == number) {
            return;
        }
        let api = ui_core::services::application(cx);
        self.page_refresh = None;
        let uid = self.uid;
        let revision = self.revision;
        let task = cx.spawn(async move |view, cx| {
            let request = cx
                .background_executor()
                .spawn(async move {
                    let identity = VideoIdentity::selected(&api)?;
                    let account = identity.as_ref().map(VideoIdentity::account);
                    if account.as_ref().map(|account| account.mid) != uid {
                        return Err(RequestError::Unavailable("主账号已切换".into()));
                    }
                    if let (Some(category), Some(account)) = (category, account.as_ref()) {
                        return Page::category(&api, account, category, number);
                    }
                    let source =
                        source.ok_or_else(|| RequestError::Unavailable("收藏夹不可用".into()))?;
                    let (batch, _) = source.resources(
                        &api,
                        Some(number),
                        reverse,
                        account.map(|account| account.cookie),
                    )?;
                    Ok(Page::Resources(batch))
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                if revision != AccountChanges::revision(cx, Purpose::Main) {
                    view.refresh_account(cx);
                    return;
                }
                if let Read::Ready(data) = &mut view.data {
                    match request {
                        Ok(batch) => data.extend(batch),
                        Err(error) => data.set_next(Append::Failed { page: number, error }),
                    }
                    cx.notify();
                }
            });
        });
        data.set_next(Append::Loading { _task: task });
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(first: u64, last: u64, more: bool) -> FavoritePage {
        FavoritePage {
            complete: false,
            total: Some(43),
            info: None,
            has_more: more,
            items: (first..=last)
                .map(|number| FavoriteResource {
                    id: Some(ResourceId::video(NonZeroU64::new(number).unwrap())),
                    title: format!("Rust {number}"),
                    owner_id: None,
                    subtitle: String::new(),
                    cover: None,
                    target: None,
                    duration: None,
                    added_at: None,
                    views: None,
                })
                .collect(),
        }
    }

    #[test]
    fn stale_folders_reopen_with_their_own_items_and_cursor_only_for_the_original_account() {
        let store = ui_core::snapshot::fixtures::Snapshots::stale();
        let uid = NonZeroU64::MIN;
        let id = NonZeroU64::new(2).unwrap();
        let snapshot = snapshots::favorite_page(uid, id);
        snapshot.write(&store, &response(1, 20, true));
        let (cached, fetch) = LoadMode::Open.plan(|| snapshot.read(&store));
        let page = cached.unwrap();
        assert!(fetch && page.has_more);
        assert_eq!(page.items[19].id, Some(ResourceId::video(NonZeroU64::new(20).unwrap())));
        assert!(snapshots::favorite_page(id, id).read(&store).into_value().is_none());
        assert!(snapshots::favorite_page(uid, uid).read(&store).into_value().is_none());
        snapshot.remove(&store);
        assert!(snapshot.read(&store).into_value().is_none());
    }

    #[test]
    fn folder_appends_all_43_in_both_orders_and_stops() {
        let source = Source::Favorites(
            FavoriteScope::Folder(NonZeroU64::MIN),
            String::new(),
            FavoriteOrder::Added,
        );
        for reverse in [false, true] {
            let get = |number| {
                let (items, _) = source
                    .resource_batch(number, reverse, |number| {
                        Ok(match number {
                            1 => response(1, 20, true),
                            2 => response(21, 40, true),
                            3 => response(41, 43, false),
                            _ => panic!("unexpected page {number}"),
                        })
                    })
                    .unwrap();
                Page::Resources(items)
            };
            let mut page = get(None);
            for expected in [2, if reverse { 1 } else { 3 }] {
                let Append::Ready(next) = *page.next() else {
                    panic!()
                };
                assert_eq!(next.get(), expected);
                page.extend(get(Some(next)));
            }
            assert!(matches!(page.next(), Append::Finished));
            let Page::Resources(data) = page else { panic!() };
            let mut ids = data
                .items
                .iter()
                .map(|item| item.id.unwrap().id.get())
                .collect::<Vec<_>>();
            if reverse {
                ids.reverse();
            }
            assert_eq!(ids, (1..=43).collect::<Vec<_>>());
        }
    }

    #[test]
    fn complete_seasons_filter_once_and_keep_reverse_order() {
        let source = Source::SubscribedSeason(NonZeroU64::MIN, "rust 4".into());
        let (batch, _) = source
            .resource_batch(None, true, |number| {
                assert_eq!(number, 1);
                Ok(FavoritePage { complete: true, ..response(1, 43, true) })
            })
            .unwrap();
        assert!(matches!(batch.next, Append::Finished));
        assert_eq!(
            batch
                .items
                .iter()
                .map(|item| item.id.unwrap().id.get())
                .collect::<Vec<_>>(),
            [43, 42, 41, 40, 4]
        );
    }

    #[test]
    fn overlapping_pages_keep_positions_and_a_repeated_page_stops() {
        let source = Source::SubscribedSeason(NonZeroU64::MIN, String::new());
        let get = |first, last| {
            Page::Resources(
                source
                    .resource_batch(None, false, |_| Ok(response(first, last, true)))
                    .unwrap()
                    .0,
            )
        };
        let mut page = get(1, 20);
        page.extend(get(19, 38));
        assert!(matches!(page.next(), Append::Ready(_)));
        page.extend(get(19, 38));
        assert!(matches!(page.next(), Append::Finished));
        let Page::Resources(data) = page else { panic!() };
        assert_eq!(data.items.len(), 38);
        assert_eq!(data.positions[&ResourceId::video(NonZeroU64::new(20).unwrap())], 19);
        assert_eq!(data.items[20].id.unwrap().id.get(), 21);
    }
}
