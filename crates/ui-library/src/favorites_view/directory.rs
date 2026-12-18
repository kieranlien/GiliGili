use super::*;
use app_core::favorites::Subscription as Collection;
use ui_core::snapshot::AppendPage;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Group {
    Folders,
    Subscriptions,
    Other,
}

#[derive(Clone)]
pub(super) struct CollapsedGroups(BTreeSet<Group>);

impl Default for CollapsedGroups {
    fn default() -> Self {
        Self(BTreeSet::from([Group::Subscriptions]))
    }
}

impl CollapsedGroups {
    pub(super) fn is_open(&self, group: Group) -> bool {
        !self.0.contains(&group)
    }

    pub(super) fn toggle(&mut self, group: Group) {
        if !self.0.remove(&group) {
            self.0.insert(group);
        }
    }
}

pub(super) struct FolderPage {
    id: NonZeroU64,
    resources: Resources,
    details: CollectionDetails,
    scroll: gpui_kit::Point<gpui_kit::Pixels>,
    loaded: std::time::Instant,
}

#[derive(Default)]
pub(super) struct Directory {
    pub(super) recent: std::collections::VecDeque<FolderPage>,
    pub(super) loaded: Option<std::time::Instant>,
    pub(super) restore_offset: Option<(NonZeroU64, f32)>,
    pub(super) collapsed: CollapsedGroups,
    pub(super) scroll: ScrollHandle,
    pub(super) started: bool,
    pub(super) expanded: bool,
    pub(super) subscriptions: Vec<Collection>,
    pub(super) next: AppendPage,
}

impl FavoritesView {
    pub(super) fn reset_location(&mut self, location: Location, tab: FavoritesTab) {
        self.search_delay = None;
        self.keyword.clear();
        self.reset_input = true;
        self.reverse = matches!(location, Location::Detail { id: SubscriptionId::Season(_), .. });
        self.order = FavoriteOrder::Added;
        self.location = location;
        self.tab = tab;
        self.details = CollectionDetails::default();
        self.batch_selection = None;
        self.selected_notes.clear();
        self.panel = None;
        self.scope = SearchScope::Current;
    }

    pub(super) fn select_directory_item(
        &mut self,
        location: Location,
        tab: FavoritesTab,
        cx: &mut Context<Self>,
    ) {
        if self.work.is_some() || self.panel.is_some() || self.refresh_account(cx) {
            return;
        }
        let previous = self.current_folder().filter(|_| {
            self.order == FavoriteOrder::Added && self.keyword.is_empty() && !self.reversed()
        });
        let revision = ui_core::services::application(cx).favorites_revision();
        self.page_refresh = None;
        if let Some(directory) = &mut self.directory {
            directory.expanded = false;
            directory.restore_offset = None;
            if self.content_revision != revision || ui_core::services::CachePolicy::constrained(cx) {
                directory.recent.clear();
            } else if let Some(id) = previous
                && let Some(loaded) = directory.loaded.take()
                && matches!(&self.data, Read::Ready(Page::Resources(resources)) if !matches!(resources.next, Append::Loading { .. }) && resources.items.len() <= 200)
                && let Read::Ready(Page::Resources(resources)) = std::mem::take(&mut self.data)
            {
                directory.recent.retain(|item| item.id != id);
                directory.recent.push_front(FolderPage {
                    id,
                    resources,
                    details: std::mem::take(&mut self.details),
                    scroll: self.scroll.offset(),
                    loaded,
                });
                directory.recent.truncate(4);
            }
        }
        self.reset_location(location, tab);
        if let Some(id) = self.current_folder()
            && let Some(directory) = &mut self.directory
            && let Some(index) = directory.recent.iter().position(|item| item.id == id)
            && let Some(page) = directory.recent.remove(index)
        {
            directory.loaded = Some(page.loaded);
            self.scroll.set_offset(page.scroll);
            self.details = page.details;
            self.data = Read::Ready(Page::Resources(page.resources));
            self.refresh_stale_folder(cx);
            cx.notify();
        } else {
            self.first(cx);
        }
    }

    pub(super) fn install_folders(&mut self, folders: Vec<Folder>) {
        if let Some(directory) = &mut self.directory {
            directory
                .recent
                .retain(|entry| folders.iter().any(|folder| folder.id == entry.id));
        }
        self.folders = folders;
        if let Location::Detail {
            id: SubscriptionId::Folder(id),
            origin: DetailOrigin::Folder,
            ..
        } = self.location
            && !self.folders.iter().any(|folder| folder.id == id)
        {
            self.reset_location(Location::Favorites, FavoritesTab::Videos);
        }
        if let Location::Detail {
            id: SubscriptionId::Folder(id),
            title,
            origin: DetailOrigin::Folder,
        } = &mut self.location
            && let Some(folder) = self.folders.iter().find(|folder| folder.id == *id)
        {
            title.clone_from(&folder.title);
        }
        self.select_default_folder();
    }

    pub(super) fn select_default_folder(&mut self) {
        if matches!(self.location, Location::Favorites)
            && self.tab == FavoritesTab::Videos
            && let Some(folder) = default_folder(&self.folders)
        {
            self.location = Location::Detail {
                id: SubscriptionId::Folder(folder.id),
                title: folder.title.clone(),
                origin: DetailOrigin::Folder,
            };
        }
    }

    pub(super) fn load_subscriptions(&mut self, reset: bool, cx: &mut Context<Self>) {
        let (Some(directory), Some(uid)) = (&mut self.directory, self.uid) else {
            return;
        };
        if reset {
            directory.started = true;
            directory.next = AppendPage::default();
        }
        let Some(page) = directory.next.page_to_load() else {
            return;
        };
        let api = ui_core::services::application(cx);
        let revision = self.revision;
        let task = cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let identity = VideoIdentity::selected(&api)?
                        .filter(|identity| identity.mid() == uid)
                        .ok_or_else(|| RequestError::Unavailable("主账号已切换".into()))?;
                    api.favorites().favorite_subscriptions(
                        uid,
                        u64::from(page.get()),
                        identity.account().cookie,
                    )
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                if revision != AccountChanges::revision(cx, Purpose::Main) {
                    view.refresh_account(cx);
                    return;
                }
                let Some(directory) = &mut view.directory else {
                    return;
                };
                directory.next = match result {
                    Ok(data) => {
                        if page.get() == 1 {
                            directory.subscriptions.clear();
                        }
                        directory.subscriptions.extend(data.items);
                        AppendPage::after(page, data.has_more)
                    }
                    Err(error) => AppendPage::Failed { page, error },
                };
                cx.notify();
            });
        });
        directory.next = AppendPage::Loading { _task: task };
        cx.notify();
    }
}

pub(super) fn default_folder(folders: &[Folder]) -> Option<&Folder> {
    folders
        .iter()
        .find(|folder| folder.is_default())
        .or_else(|| folders.first())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_subscriptions_start_collapsed_and_toggles_are_independent() {
        let mut groups = CollapsedGroups::default();
        assert!(groups.is_open(Group::Folders));
        assert!(groups.is_open(Group::Other));
        assert!(!groups.is_open(Group::Subscriptions));
        groups.toggle(Group::Subscriptions);
        groups.toggle(Group::Folders);
        assert!(groups.is_open(Group::Subscriptions));
        assert!(!groups.is_open(Group::Folders));
        assert!(groups.is_open(Group::Other));
    }
}
