use std::num::{NonZeroU32, NonZeroU64};
use std::time::Duration;

use app_core::{
    Episode,
    accounts::Identity,
    history::{
        AccountResume, HistoryResult, LocalWatch, PlaybackActivity, PlaybackHistory, PlaybackSettings,
        RemotePlaybackActivity, ResumePoint, WatchPoint, WatchProgress,
    },
    links::{Bvid, LinkTarget, VideoId, VideoLink},
    list::{EpisodeHistory, EpisodeWatchStatus},
};
use chrono::{DateTime, TimeDelta};
use rusqlite::{Connection, Error};
use serde_json::json;
use storage::history::{HistoryPreferences, HistoryStore};
use tempfile::tempdir;

fn resume_point(cid: u64, part: u32, position_ms: u64) -> HistoryResult<ResumePoint> {
    Ok(ResumePoint {
        cid: cid.try_into()?,
        part: part.try_into()?,
        position: Duration::from_millis(position_ms),
    })
}

fn guest_position(store: &HistoryStore, video: &Bvid) -> HistoryResult<Option<ResumePoint>> {
    Ok(store.resume(Identity::Guest, video)?.map(|(_, point)| point))
}

#[test]
fn seek_settings_reopen_with_the_saved_preset() -> HistoryResult<()> {
    let directory = tempdir()?;
    let path = directory.path().join("history.sqlite");
    let store = HistoryStore::open(&path)?;
    assert_eq!(store.playback_settings()?, PlaybackSettings { seek_seconds: 5 });

    let connection = Connection::open(&path)?;
    connection.execute("INSERT INTO playback_settings VALUES (1, 0, 10)", [])?;
    assert_eq!(store.playback_settings()?, PlaybackSettings { seek_seconds: 10 });
    let settings = PlaybackSettings { seek_seconds: 15 };
    store.set_playback_settings(settings)?;
    drop(store);
    let reopened = HistoryStore::open(&path)?;
    assert_eq!(reopened.playback_settings()?, settings);
    Ok(())
}

#[test]
fn legacy_playback_preferences_restore_seek_seconds() -> HistoryResult<()> {
    let directory = tempdir()?;
    let store = HistoryStore::open(directory.path().join("history.sqlite"))?;
    let mut backup = serde_json::to_value(HistoryPreferences::default()).unwrap();
    backup["playback"] = json!({"double_click_seek": false, "seek_seconds": 15});
    let mut preferences: HistoryPreferences = serde_json::from_value(backup).unwrap();
    preferences.normalize().unwrap();
    store.restore_preferences(&preferences)?;
    assert_eq!(store.playback_settings()?, PlaybackSettings { seek_seconds: 15 });
    let exported = serde_json::to_value(store.backup_preferences()?).unwrap();
    assert_eq!(exported["playback"], json!({"double_click_seek": true, "seek_seconds": 15}));
    Ok(())
}

#[test]
fn playback_keeps_the_latest_part_per_video_and_clears_only_matching_cids() -> HistoryResult<()> {
    let directory = tempdir()?;
    let path = directory.path().join("history.sqlite");
    let video = Bvid::parse("BV1xx411c7mD").unwrap();
    let another_video = Bvid::parse("BV1Q541167Qg").unwrap();
    let first = resume_point(20, 1, 1_234)?;
    let second = resume_point(30, 2, 2_345)?;
    let other = resume_point(40, 1, 3_456)?;
    let store = HistoryStore::open(&path)?;
    assert_eq!(guest_position(&store, &video)?, None);
    store.save_resume(&video, first)?;
    store.save_resume(&another_video, other)?;
    store.save_resume(
        &video,
        ResumePoint {
            position: Duration::from_micros(2_345_999),
            ..second
        },
    )?;
    drop(store);

    let reopened = HistoryStore::open(&path)?;
    assert_eq!(guest_position(&reopened, &video)?, Some(second));
    assert!(
        reopened.resume(Identity::Guest, &video)?.unwrap().0
            > reopened.resume(Identity::Guest, &another_video)?.unwrap().0
    );
    reopened.clear_resume(&video, first.cid)?;
    reopened.save_resume(&video, resume_point(20, 1, 0)?)?;
    assert_eq!(guest_position(&reopened, &video)?, Some(second));
    reopened.save_resume(&video, ResumePoint { position: Duration::from_micros(999), ..second })?;
    assert_eq!(guest_position(&reopened, &video)?, None);
    assert_eq!(guest_position(&reopened, &another_video)?, Some(other));
    reopened.clear_resume(&another_video, other.cid)?;
    assert_eq!(guest_position(&reopened, &another_video)?, None);
    Ok(())
}

#[test]
fn playback_rejects_values_outside_sqlite_integer_range() -> HistoryResult<()> {
    let directory = tempdir()?;
    let path = directory.path().join("history.sqlite");
    let video = Bvid::parse("BV1xx411c7mD").unwrap();
    let max = i64::MAX.cast_unsigned();
    let last_valid = resume_point(max, u32::MAX, max)?;
    let store = HistoryStore::open(&path)?;
    store.save_resume(&video, last_valid)?;
    assert!(matches!(
        store.save_resume(&video, resume_point(max + 1, 1, 1)?),
        Err(error) if matches!(error.downcast_ref::<Error>(), Some(Error::ToSqlConversionFailure(_)))
    ));
    assert!(matches!(
        store.save_resume(&video, resume_point(1, 1, max + 1)?),
        Err(error) if matches!(error.downcast_ref::<Error>(), Some(Error::ToSqlConversionFailure(_)))
    ));
    assert!(matches!(
        store.clear_resume(&video, NonZeroU64::new(max + 1).unwrap()),
        Err(error) if matches!(error.downcast_ref::<Error>(), Some(Error::ToSqlConversionFailure(_)))
    ));
    drop(store);

    let reopened = HistoryStore::open(&path)?;
    assert_eq!(guest_position(&reopened, &video)?, Some(last_valid));
    Ok(())
}

#[test]
fn playback_migrates_legacy_rows_without_changing_recency() -> HistoryResult<()> {
    let directory = tempdir()?;
    let path = directory.path().join("history.sqlite");
    Connection::open(&path)?.execute_batch(
        "CREATE TABLE playback_resume (
            bvid TEXT PRIMARY KEY,
            cid INTEGER NOT NULL CHECK (cid > 0),
            part INTEGER NOT NULL CHECK (part > 0),
            position_ms INTEGER NOT NULL CHECK (position_ms > 0)
        ) STRICT;
        INSERT INTO playback_resume (rowid, bvid, cid, part, position_ms) VALUES
            (4, 'BV1xx411c7mD', 20, 1, 1234),
            (12, 'BV1Q541167Qg', 30, 2, 2345);",
    )?;

    let first = Bvid::parse("BV1xx411c7mD").unwrap();
    let second = Bvid::parse("BV1Q541167Qg").unwrap();
    let store = HistoryStore::open(&path)?;
    assert_eq!(store.resume(Identity::Guest, &first)?, Some((4, resume_point(20, 1, 1_234)?)));
    assert_eq!(
        store.resume(Identity::Guest, &second)?,
        Some((12, resume_point(30, 2, 2_345)?))
    );
    let activity = store.playback_activity(Identity::Guest, &[first.clone(), second.clone()])?;
    assert_eq!(activity[&first][0].recency, 4);
    assert_eq!(activity[&first][0].cid, NonZeroU64::new(20));
    assert_eq!(activity[&first][0].watched_at, None);
    assert_eq!(activity[&second][0].recency, 12);
    let history = store.guest_history("", None)?;
    let latest = &history.items[0];
    assert_eq!(latest.title, second.as_str());
    assert_eq!(latest.cover, None);
    assert_eq!(
        latest.target,
        Some(LinkTarget::Video(VideoLink {
            id: VideoId::Bv(second.clone()),
            part: NonZeroU32::new(2),
            start: Some(Duration::from_millis(2_345)),
        }))
    );
    assert_eq!(store.account_resume(NonZeroU64::MIN, &first)?, AccountResume::default());
    let anonymous_rows: usize = Connection::open(&path)?.query_row(
        "SELECT count(*) FROM playback_resume WHERE account_uid = '0'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(anonymous_rows, 2);
    store.save_resume(&first, resume_point(40, 3, 3_456)?)?;
    drop(store);

    let reopened = HistoryStore::open(&path)?;
    let (recency, saved) = reopened.resume(Identity::Guest, &first)?.unwrap();
    assert!(recency > 12);
    assert_eq!(saved, resume_point(40, 3, 3_456)?);
    assert_eq!(reopened.resume(Identity::Guest, &second)?.unwrap().0, 12);
    Ok(())
}

#[test]
fn playback_activity_migrates_existing_part_history() -> HistoryResult<()> {
    let directory = tempdir()?;
    let path = directory.path().join("history.sqlite");
    let video = Bvid::parse("BV1xx411c7mD").unwrap();
    let uid = NonZeroU64::MIN;
    let single_row = Bvid::parse("BV1Q541167Qg").unwrap();
    Connection::open(&path)?.execute_batch(
        "CREATE TABLE playback_activity (
            recency INTEGER PRIMARY KEY,
            account_uid TEXT NOT NULL,
            bvid TEXT NOT NULL,
            part INTEGER NOT NULL CHECK (part > 0),
            position_ms INTEGER NOT NULL CHECK (position_ms >= -1 AND position_ms <> 0),
            UNIQUE (account_uid, bvid, part)
        ) STRICT;
        INSERT INTO playback_activity VALUES
            (7, '1', 'BV1xx411c7mD', 2, -1),
            (10, '1', 'BV1xx411c7mD', 3, 2000),
            (5, '1', 'BV1Q541167Qg', 1, -1);",
    )?;

    let store = HistoryStore::open(&path)?;
    let identity = Identity::Saved(uid);
    let activity = store.playback_activity(identity, std::slice::from_ref(&video))?;
    assert_eq!(activity[&video][0].recency, 10);
    assert_eq!(activity[&video][1].recency, 7);
    assert_eq!(activity[&video][1].progress, WatchProgress::Completed);
    assert!(
        activity[&video]
            .iter()
            .all(|event| event.watched_at.is_none() && event.cid.is_none())
    );

    let episodes = [
        collection_episode(VideoId::Bv(video.clone()), Some(3), None),
        collection_episode(VideoId::Bv(video.clone()), Some(2), None),
        collection_episode(VideoId::Bv(video), None, Some(50)),
        collection_episode(VideoId::Bv(single_row), None, Some(60)),
    ];
    let history = EpisodeHistory::load(&episodes, identity, &store, &[])?;
    assert_eq!(history.latest(), Some(0));
    assert_eq!(history.status(1), Some(EpisodeWatchStatus::Completed));
    assert_eq!(history.status(2), None);
    assert_eq!(history.status(3), Some(EpisodeWatchStatus::Completed));
    Ok(())
}

#[test]
fn playback_activity_persists_parts_independently_of_scoped_resume() -> HistoryResult<()> {
    let directory = tempdir()?;
    let path = directory.path().join("history.sqlite");
    let video = Bvid::parse("BV1xx411c7mD").unwrap();
    let synced_only = Bvid::parse("BV1Q541167Qg").unwrap();
    let at_start = Bvid::parse("BV1gx411c7mD").unwrap();
    let uid = NonZeroU64::MIN;
    let account = Identity::Saved(uid);
    let guest = Identity::Guest;
    let first = resume_point(20, 1, 1_234)?;
    let second = resume_point(30, 2, 2_345)?;

    drop(HistoryStore::open(&path)?);
    Connection::open(&path)?.execute_batch(
        "DROP TABLE playback_activity;
         INSERT INTO playback_resume
             (rowid, account_uid, bvid, cid, part, position_ms, last_synced_cid, last_synced_ms)
         VALUES
             (4, '0', 'BV1xx411c7mD', 20, 1, 1234, NULL, NULL),
             (12, '1', 'BV1xx411c7mD', 30, 2, -1, NULL, NULL),
             (13, '1', 'BV1Q541167Qg', NULL, NULL, NULL, 40, -1),
             (14, '1', 'BV1gx411c7mD', 50, 1, 0, 50, -1);",
    )?;

    let targets = [video.clone(), synced_only, at_start, video.clone()];
    let store = HistoryStore::open(&path)?;
    let account_activity = store.playback_activity(account, &targets)?;
    assert_eq!(account_activity.len(), 1);
    assert_eq!(
        account_activity[&video],
        [PlaybackActivity {
            part: second.part,
            cid: Some(second.cid),
            recency: 12,
            watched_at: None,
            progress: WatchProgress::Completed,
        }]
    );
    assert!(
        store
            .playback_activity(Identity::Saved(NonZeroU64::MAX), &targets)?
            .is_empty()
    );
    assert!(store.playback_activity(guest, &targets[1..3])?.is_empty());
    assert!(store.playback_activity(guest, &[])?.is_empty());

    store.save_resume(&video, second)?;
    store.save_guest_completion(&video, first.cid, first.part)?;
    assert_eq!(guest_position(&store, &video)?, Some(second));
    let guest_activity = store.playback_activity(guest, &targets)?;
    let [completed, in_progress] = guest_activity[&video].as_slice() else {
        panic!("expected one activity per part");
    };
    assert_eq!(completed.part, first.part);
    assert_eq!(completed.cid, Some(first.cid));
    assert!(completed.watched_at.is_some());
    assert_eq!(completed.progress, WatchProgress::Completed);
    assert_eq!(in_progress.part, second.part);
    assert_eq!(in_progress.cid, Some(second.cid));
    assert!(in_progress.watched_at.is_some());
    assert_eq!(in_progress.progress, WatchProgress::At(second.position));
    assert!(completed.recency > in_progress.recency);
    assert!(in_progress.recency > 12);

    store.save_resume(&video, resume_point(20, 1, 0)?)?;
    store.save_account_resume(
        uid,
        &video,
        LocalWatch {
            part: second.part,
            point: WatchPoint {
                cid: second.cid,
                progress: WatchProgress::At(Duration::ZERO),
            },
        },
    )?;
    assert_eq!(store.playback_activity(guest, &targets)?, guest_activity);
    assert_eq!(store.playback_activity(account, &targets)?, account_activity);
    store.save_guest_completion(&video, second.cid, second.part)?;
    assert_eq!(guest_position(&store, &video)?, None);
    drop(store);

    let reopened = HistoryStore::open(&path)?;
    let activity = reopened.playback_activity(guest, &targets)?;
    assert_eq!(
        activity[&video].iter().map(|event| event.part).collect::<Vec<_>>(),
        [second.part, first.part]
    );
    assert!(
        activity[&video]
            .iter()
            .all(|event| event.progress == WatchProgress::Completed)
    );
    assert!(activity[&video][0].recency > completed.recency);
    assert_eq!(reopened.playback_activity(account, &targets)?, account_activity);

    reopened.save_resume(&video, first)?;
    let activity = reopened.playback_activity(guest, &targets)?;
    assert_eq!(activity[&video][0].part, first.part);
    assert_eq!(activity[&video][0].progress, WatchProgress::At(first.position));
    assert!(activity[&video][0].recency > activity[&video][1].recency);
    Ok(())
}

#[test]
fn long_collection_locates_latest_watch_independently_of_the_opened_episode() -> HistoryResult<()> {
    let directory = tempdir()?;
    let store = HistoryStore::open(directory.path().join("history.sqlite"))?;
    let mut episodes: Vec<_> = (1..=808)
        .map(|aid| Episode {
            cover: None,
            link: VideoLink {
                id: VideoId::Av(NonZeroU64::new(aid).unwrap()),
                part: None,
                start: None,
            },
            cid: None,
            title: aid.to_string(),
            duration: None,
        })
        .collect();
    let previous = Bvid::from_aid(NonZeroU64::new(28).unwrap()).unwrap();
    let last = Bvid::from_aid(NonZeroU64::new(736).unwrap()).unwrap();
    let current = 401;
    let resume = resume_point(42, 2, 1_234)?;
    episodes[734].link.id = VideoId::Bv(last.clone());
    episodes[735].link.part = Some(resume.part);

    store.save_guest_completion(&previous, resume.cid, NonZeroU32::MIN)?;
    store.save_resume(&last, resume)?;
    store.save_resume(&Bvid::parse("BV1Q541167Qg").unwrap(), resume)?;

    let history = EpisodeHistory::load(&episodes, Identity::Guest, &store, &[])?;
    assert_eq!(history.latest(), Some(735));
    assert_eq!(history.status(735), Some(EpisodeWatchStatus::Watched));
    assert_eq!(history.status(27), Some(EpisodeWatchStatus::Completed));
    assert_eq!(history.status(current), None);
    Ok(())
}

fn collection_episode(id: VideoId, part: Option<u32>, cid: Option<u64>) -> Episode {
    Episode {
        cover: None,
        link: VideoLink {
            id,
            part: part.and_then(NonZeroU32::new),
            start: None,
        },
        cid: cid.and_then(NonZeroU64::new),
        title: String::new(),
        duration: None,
    }
}

#[test]
fn collection_matches_cloud_activity_without_changing_the_opened_episode() -> HistoryResult<()> {
    let directory = tempdir()?;
    let store = HistoryStore::open(directory.path().join("history.sqlite"))?;
    let aid = NonZeroU64::MIN;
    let video = Bvid::from_aid(aid).unwrap();
    let other_video = Bvid::from_aid(NonZeroU64::new(2).unwrap()).unwrap();
    let opened = Bvid::from_aid(NonZeroU64::new(3).unwrap()).unwrap();
    let episodes = [
        collection_episode(VideoId::Av(aid), Some(2), Some(30)),
        collection_episode(VideoId::Bv(video.clone()), Some(2), Some(40)),
        collection_episode(VideoId::Bv(video.clone()), Some(3), None),
        collection_episode(VideoId::Bv(video.clone()), None, None),
        collection_episode(VideoId::Bv(opened), Some(1), None),
        collection_episode(VideoId::Bv(other_video.clone()), Some(1), None),
        collection_episode(VideoId::Bv(other_video.clone()), None, Some(50)),
        collection_episode(VideoId::Bv(other_video.clone()), None, None),
    ];
    let watched_at = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let watched = WatchProgress::At(Duration::from_secs(30));
    let remote = [
        RemotePlaybackActivity {
            bvid: video.clone(),
            part: NonZeroU32::new(3),
            cid: None,
            watched_at: watched_at - TimeDelta::seconds(1),
            progress: watched,
        },
        RemotePlaybackActivity {
            bvid: video,
            part: NonZeroU32::new(2),
            cid: NonZeroU64::new(30),
            watched_at,
            progress: WatchProgress::Completed,
        },
        RemotePlaybackActivity {
            bvid: other_video,
            part: None,
            cid: None,
            watched_at: watched_at - TimeDelta::seconds(2),
            progress: watched,
        },
    ];
    let history = EpisodeHistory::load(&episodes, Identity::Saved(aid), &store, &remote)?;
    assert_eq!(history.latest(), Some(0));
    assert_eq!(
        (0..episodes.len())
            .map(|index| history.status(index))
            .collect::<Vec<_>>(),
        [
            Some(EpisodeWatchStatus::Completed),
            None,
            Some(EpisodeWatchStatus::Watched),
            Some(EpisodeWatchStatus::Completed),
            None,
            None,
            None,
            Some(EpisodeWatchStatus::Watched),
        ]
    );
    let guest = EpisodeHistory::load(&episodes, Identity::Guest, &store, &remote)?;
    assert_eq!(guest.latest(), None);
    Ok(())
}

#[test]
fn collection_orders_local_and_cloud_replays_and_preserves_completion() -> HistoryResult<()> {
    let directory = tempdir()?;
    let store = HistoryStore::open(directory.path().join("history.sqlite"))?;
    let uid = NonZeroU64::MIN;
    let identity = Identity::Saved(uid);
    let video = Bvid::from_aid(uid).unwrap();
    let other_video = Bvid::from_aid(NonZeroU64::new(2).unwrap()).unwrap();
    let episodes = [
        collection_episode(VideoId::Bv(video.clone()), None, None),
        collection_episode(VideoId::Bv(other_video.clone()), None, None),
    ];
    store.save_account_resume(
        uid,
        &video,
        LocalWatch {
            part: NonZeroU32::MIN,
            point: WatchPoint {
                cid: NonZeroU64::MIN,
                progress: WatchProgress::Completed,
            },
        },
    )?;
    let targets = [video.clone(), other_video.clone()];
    let activity = store.playback_activity(identity, &targets)?;
    let local_time = activity[&video][0].watched_at.unwrap();
    let watch = WatchProgress::At(Duration::from_secs(30));
    let mut remote = vec![RemotePlaybackActivity {
        bvid: other_video.clone(),
        part: None,
        cid: None,
        watched_at: local_time - TimeDelta::seconds(1),
        progress: watch,
    }];

    let history = EpisodeHistory::load(&episodes, identity, &store, &remote)?;
    assert_eq!(history.latest(), Some(0));
    assert_eq!(history.status(1), Some(EpisodeWatchStatus::Watched));

    remote[0].watched_at = local_time + TimeDelta::seconds(1);
    let history = EpisodeHistory::load(&episodes, identity, &store, &remote)?;
    assert_eq!(history.latest(), Some(1));

    remote.push(RemotePlaybackActivity {
        bvid: video.clone(),
        part: None,
        cid: None,
        watched_at: local_time + TimeDelta::seconds(2),
        progress: watch,
    });
    let history = EpisodeHistory::load(&episodes, identity, &store, &remote)?;
    assert_eq!(history.latest(), Some(0));
    assert_eq!(history.status(0), Some(EpisodeWatchStatus::Completed));
    assert_eq!(store.playback_activity(identity, &targets)?, activity);
    assert_eq!(store.account_resume(uid, &other_video)?, AccountResume::default());
    Ok(())
}

#[test]
fn playback_keeps_account_progress_and_its_sync_baseline_independent() -> HistoryResult<()> {
    let directory = tempdir()?;
    let path = directory.path().join("history.sqlite");
    let video = Bvid::parse("BV1xx411c7mD").unwrap();
    let account = NonZeroU64::MIN;
    let other_account = NonZeroU64::MAX;
    let anonymous = resume_point(20, 1, 5_000)?;
    let completed = WatchPoint {
        cid: anonymous.cid,
        progress: WatchProgress::Completed,
    };
    let at_start = WatchPoint {
        cid: NonZeroU64::new(30).unwrap(),
        progress: WatchProgress::At(Duration::ZERO),
    };
    let synced_start = WatchPoint {
        cid: completed.cid,
        progress: WatchProgress::At(Duration::ZERO),
    };
    let local = LocalWatch { point: at_start, part: NonZeroU32::new(2).unwrap() };
    let other_local = LocalWatch { point: completed, part: anonymous.part };

    let store = HistoryStore::open(&path)?;
    store.save_resume(&video, anonymous)?;
    assert_eq!(store.resume(Identity::Saved(account), &video)?.map(|(_, point)| point), None);
    store.save_synced_resume(account, &video, completed)?;
    assert_eq!(store.resume(Identity::Saved(account), &video)?.map(|(_, point)| point), None);
    assert_eq!(
        store.account_resume(account, &video)?,
        AccountResume { local: None, last_synced: Some(completed) }
    );
    store.save_account_resume(account, &video, local)?;
    assert_eq!(store.resume(Identity::Saved(account), &video)?, None);
    assert_eq!(
        store.account_resume(account, &video)?,
        AccountResume { local: Some(local), last_synced: Some(completed) }
    );
    store.save_account_resume(other_account, &video, other_local)?;
    assert_eq!(store.resume(Identity::Saved(other_account), &video)?, None);
    assert_eq!(guest_position(&store, &video)?, Some(anonymous));
    store.clear_resume(&video, anonymous.cid)?;
    store.save_synced_resume(account, &video, synced_start)?;
    drop(store);

    let reopened = HistoryStore::open(&path)?;
    assert_eq!(guest_position(&reopened, &video)?, None);
    assert_eq!(
        reopened.account_resume(account, &video)?,
        AccountResume {
            local: Some(local),
            last_synced: Some(synced_start),
        }
    );
    assert_eq!(
        reopened.account_resume(other_account, &video)?,
        AccountResume { local: Some(other_local), last_synced: None }
    );
    Ok(())
}

#[test]
fn latest_scoped_resume_is_based_on_local_writes_not_sync_acknowledgments() -> HistoryResult<()> {
    let directory = tempdir()?;
    let store = HistoryStore::open(directory.path().join("history.sqlite"))?;
    let uid = NonZeroU64::MIN;
    let first = Bvid::parse("BV1xx411c7mD").unwrap();
    let second = Bvid::parse("BV1Q541167Qg").unwrap();
    let point = resume_point(20, 1, 5_000)?;
    let local = LocalWatch {
        point: WatchPoint {
            cid: point.cid,
            progress: WatchProgress::At(point.position),
        },
        part: point.part,
    };
    store.save_account_resume(uid, &first, local)?;
    store.save_account_resume(uid, &second, local)?;
    store.save_synced_resume(uid, &first, local.point)?;
    let rank = |bvid| store.resume(Identity::Saved(uid), bvid).map(|result| result.unwrap().0);
    assert!(rank(&first)? < rank(&second)?);
    store.save_account_resume(uid, &first, local)?;
    assert!(rank(&first)? > rank(&second)?);
    Ok(())
}

#[test]
fn local_history_pages_and_deletion_are_guest_only() -> HistoryResult<()> {
    use app_core::list::{Cursor, ListKey};
    let dir = tempdir()?;
    let store = HistoryStore::open(dir.path().join("local.sqlite"))?;
    let video = Bvid::parse("BV1xx411c7mD").unwrap();
    let uid = NonZeroU64::MIN;
    for n in 1..=42 {
        store.save_resume(&video, resume_point(n, n as u32, 5000)?)?;
    }
    let watch = LocalWatch {
        part: NonZeroU32::MIN,
        point: WatchPoint { cid: uid, progress: WatchProgress::Completed },
    };
    store.save_account_resume(uid, &video, watch)?;
    let first = store.guest_history("bv1xx", None)?;
    assert_eq!(first.items.len(), 40);
    let Some(Cursor::Local(before)) = first.next else {
        panic!()
    };
    assert_eq!(store.guest_history("", Some(before))?.items.len(), 2);
    assert!(store.guest_history("absent", None)?.items.is_empty());
    let Some(ListKey::History(key)) = first.items[0].key.clone() else {
        panic!()
    };
    store.delete_guest_history(Some(&[key]))?;
    assert!(guest_position(&store, &video)?.is_none());
    store.delete_guest_history(None)?;
    assert!(store.guest_history("", None)?.items.is_empty());
    assert_eq!(store.account_resume(uid, &video)?.local, Some(watch));
    assert_eq!(store.playback_activity(Identity::Saved(uid), &[video])?.len(), 1);
    Ok(())
}

#[test]
fn metadata_restore_enriches_only_existing_guest_activity() -> HistoryResult<()> {
    let dir = tempdir()?;
    let store = HistoryStore::open(dir.path().join("metadata.sqlite"))?;
    let video = Bvid::parse("BV1xx411c7mD").unwrap();
    let point = resume_point(17, 2, 5500)?;
    let detail = app_core::VideoDetail {
        bvid: video.clone(),
        aid: None,
        title: "示例视频".into(),
        owner: "创作者".into(),
        owner_id: Some(NonZeroU64::MIN),
        owner_avatar: None,
        published_at: None,
        stats: None,
        staff: vec![],
        warning: None,
        description: String::new(),
        cover: Some("https://i0.hdslb.com/example.jpg".into()),
        collection: None,
        interactive: false,
        redirected_episode: None,
        parts: vec![app_core::VideoPart {
            number: point.part,
            cid: point.cid,
            title: "P2".into(),
            duration: Some(Duration::from_secs(77)),
        }],
        playback: Ok(()),
    };
    store.save_metadata(&detail, point.part)?;
    let data = serde_json::to_vec(&store.backup_metadata()?)?;
    store.restore_metadata(&[])?;
    let entries: Vec<storage::history::MediaMetadata> = serde_json::from_slice(&data)?;
    store.restore_metadata(&entries)?;
    assert!(store.guest_history("", None)?.items.is_empty());
    store.save_resume(&video, point)?;
    let page = store.guest_history("创作", None)?;
    assert_eq!(page.items[0].title, detail.title);
    assert_eq!(page.items[0].cover, detail.cover);
    assert_eq!(page.items[0].duration, detail.parts[0].duration);
    assert_eq!(store.guest_history("示例", None)?.items.len(), 1);
    store.delete_guest_history(None)?;
    assert!(store.backup_metadata()?.is_empty());
    Ok(())
}
