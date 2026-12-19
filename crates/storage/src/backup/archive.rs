use std::{
    io::{Cursor, Write},
    path::Path,
};

use app_core::backup::{FontChange, FontFile};

use crate::{
    accounts::AccountBackup,
    history::{LocalBlacklist, SearchHistory, SentCommentHistory},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

use super::{
    ApplyReport, BackupSettings, Header, Kind, MAX_JSON_BYTES, SettingsSnapshot, account_store,
    apply_accounts, check_size, decode_json, encode_accounts, font, history_store, read_bounded,
    update_history,
};

pub(super) const MAX_BYTES: usize = 64 * 1024 * 1024;
const MANIFEST: &str = "manifest.json";
const SETTINGS: &str = "settings.json";
const ACCOUNTS: &str = "accounts.json";
const COMMENTS: &str = "sent-comments.json";
const SEARCH: &str = "search-history.json";
const BLACKLIST: &str = "local-blacklist.json";
const MEDIA: &str = "media-metadata.json";
const FILES: [&str; 8] = [
    MEDIA,
    MANIFEST,
    SETTINGS,
    ACCOUNTS,
    COMMENTS,
    SEARCH,
    BLACKLIST,
    font::FILENAME,
];
const MAX_MANIFEST_BYTES: usize = 1024;
const MAX_SIZE_ERROR: &str = "数据包解压后超过大小限制。";
const ZIP_ERROR: &str = "ZIP 数据包结构有误。";
const WRITE_ERROR: &str = "无法生成 ZIP 数据包。";

type Reader<'a> = ZipArchive<Cursor<&'a [u8]>>;

#[derive(Deserialize, Serialize)]
struct Manifest {
    #[serde(flatten)]
    header: Header,
    custom_font: bool,
}

pub(super) struct Archive<S> {
    media: Option<Result<Vec<crate::history::MediaMetadata>, String>>,
    settings: Result<SettingsSnapshot<S>, String>,
    accounts: Result<AccountBackup, String>,
    comments: Result<SentCommentHistory, String>,
    search: Result<SearchHistory, String>,
    blacklist: Result<LocalBlacklist, String>,
    font: Result<Option<(Vec<u8>, FontFile)>, String>,
}

impl<S: BackupSettings> Archive<S> {
    pub(super) fn decode(bytes: &[u8]) -> Result<Self, String> {
        let mut zip = ZipArchive::new(Cursor::new(bytes)).map_err(|_| ZIP_ERROR)?;
        if zip.len() > FILES.len() || zip.has_duplicate_names() {
            return Err("数据包包含过多条目或重复条目。".to_owned());
        }
        zip.validate_header_consistency().map_err(|_| ZIP_ERROR)?;
        let mut expanded = 0;
        for index in 0..zip.len() {
            let file = zip.by_index_data(index).map_err(|_| ZIP_ERROR)?;
            let name = file.name().map_err(|_| ZIP_ERROR)?;
            if !FILES.contains(&name.as_ref())
                || name.as_bytes() != file.name_raw()
                || !file.is_file()
                || !matches!(file.compression(), CompressionMethod::Stored | CompressionMethod::Deflated)
            {
                return Err("数据包包含不支持的条目。".to_owned());
            }
            let size = usize::try_from(file.size()).map_err(|_| MAX_SIZE_ERROR)?;
            check_size(size, entry_limit(&name)).map_err(|_| MAX_SIZE_ERROR)?;
            expanded += size;
        }
        check_size(expanded, MAX_BYTES).map_err(|_| MAX_SIZE_ERROR)?;

        let manifest: Manifest = json_entry(&mut zip, MANIFEST)?;
        manifest.header.check(Kind::Archive)?;
        let font = if manifest.custom_font {
            entry(&mut zip, font::FILENAME).and_then(|record| {
                let validated = font::decode_record(record.clone())?;
                Ok(Some((record, validated.file)))
            })
        } else if zip.file_names_raw().any(|name| name == font::FILENAME.as_bytes()) {
            return Err(ZIP_ERROR.to_owned());
        } else {
            Ok(None)
        };
        let has_media = zip.file_names_raw().any(|n| n == MEDIA.as_bytes());
        Ok(Self {
            media: has_media.then(|| json_entry(&mut zip, MEDIA)),
            settings: entry(&mut zip, SETTINGS).and_then(|bytes| SettingsSnapshot::decode(&bytes)),
            accounts: entry(&mut zip, ACCOUNTS).and_then(|bytes| decode_json(&bytes, Kind::Accounts)),
            comments: json_entry(&mut zip, COMMENTS),
            search: json_entry(&mut zip, SEARCH),
            blacklist: json_entry(&mut zip, BLACKLIST),
            font,
        })
    }

    pub(super) fn confirmation(&self) -> String {
        let sections = [
            ("应用设置、播放和搜索偏好", self.settings.is_ok()),
            ("登录信息和账号选择", self.accounts.is_ok()),
            ("历史评论", self.comments.is_ok()),
            ("搜索记录", self.search.is_ok()),
            ("本地黑名单", self.blacklist.is_ok()),
            ("自定义字体", self.font.is_ok()),
        ];
        let (mut valid, mut invalid) = (Vec::new(), Vec::new());
        for (label, can_apply) in sections {
            if can_apply {
                valid.push(label);
            } else {
                invalid.push(label);
            }
        }
        if let Some(media) = &self.media {
            if media.is_ok() {
                valid.push("本机媒体信息")
            } else {
                invalid.push("本机媒体信息")
            }
        }
        let mut text = if valid.is_empty() {
            "此数据包没有可恢复的内容。".to_owned()
        } else {
            format!("将覆盖{}。", valid.join("、"))
        };
        if matches!(self.font, Ok(None)) {
            text.push_str("数据包未设置自定义字体，恢复时会移除本地自定义字体。");
        }
        if !invalid.is_empty() {
            text.push_str(&format!(" 以下内容无法恢复：{}。", invalid.join("、")));
        }
        text
    }

    pub(super) fn apply(self, current_settings: &S, data_dir: &Path, report: &mut ApplyReport<S>) {
        let history = history_store(data_dir);
        match self.settings {
            Ok(snapshot) => snapshot.apply(current_settings, &history, report),
            Err(error) => {
                report.record("应用设置和偏好", Err(error));
            }
        }
        apply_accounts(self.accounts, data_dir, report);
        if let Some(media) = self.media {
            report.record(
                "本机媒体信息",
                media.and_then(|entries| {
                    update_history(&history, |store| store.restore_metadata(&entries))
                }),
            );
        }
        report.record(
            "历史评论",
            self.comments.and_then(|comments| {
                update_history(&history, |store| store.restore_sent_comments(&comments))
            }),
        );
        report.record(
            "搜索记录",
            self.search.and_then(|search| {
                update_history(&history, |store| store.restore_search_history(&search))
            }),
        );
        report.record(
            "本地黑名单",
            self.blacklist.and_then(|blacklist| {
                update_history(&history, |store| store.restore_blacklist(&blacklist))
            }),
        );
        let change = self.font.and_then(|font| match font {
            Some((record, file)) => {
                font::save_record(data_dir, &record).map(|()| FontChange::Installed(file))
            }
            None => font::reset_font(data_dir).map(|()| FontChange::Removed),
        });
        report.font_change = match change {
            Ok(change) => {
                report.record("自定义字体", Ok(()));
                Some(change)
            }
            Err(error) => {
                report.record("自定义字体", Err(error));
                None
            }
        };
    }
}

fn entry_limit(name: &str) -> usize {
    match name {
        MANIFEST => MAX_MANIFEST_BYTES,
        font::FILENAME => font::MAX_RECORD_BYTES,
        _ => MAX_JSON_BYTES,
    }
}

fn entry(zip: &mut Reader<'_>, name: &str) -> Result<Vec<u8>, String> {
    let file = zip.by_name(name).map_err(|_| "数据包缺少条目或条目无法读取。")?;
    let size = usize::try_from(file.size()).map_err(|_| MAX_SIZE_ERROR)?;
    let bytes = read_bounded(file, size)?;
    if bytes.len() != size {
        return Err("数据包条目大小与记录不符。".to_owned());
    }
    Ok(bytes)
}

fn json_entry<T: DeserializeOwned>(zip: &mut Reader<'_>, name: &str) -> Result<T, String> {
    serde_json::from_slice(&entry(zip, name)?).map_err(|_| "数据包条目格式有误。".to_owned())
}

pub(super) fn encode(settings: &impl BackupSettings, data_dir: &Path) -> Result<Vec<u8>, String> {
    let history = history_store(data_dir)?;
    let font = font::load_record(data_dir)?;
    let manifest = Manifest {
        header: Header::new(Kind::Archive),
        custom_font: font.is_some(),
    };
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let mut expanded = 0;
    let mut write = |name: &str, bytes: &[u8]| {
        check_size(bytes.len(), entry_limit(name))?;
        expanded += bytes.len();
        check_size(expanded, MAX_BYTES)?;
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .unix_permissions(0o600);
        writer.start_file(name, options).map_err(|_| WRITE_ERROR)?;
        writer.write_all(bytes).map_err(|_| WRITE_ERROR)?;
        Ok::<_, String>(())
    };
    write(MANIFEST, &encode_section(&manifest)?)?;
    write(SETTINGS, &SettingsSnapshot::capture(settings, &history)?.encode()?)?;
    let media = history.backup_metadata().map_err(|_| "无法读取本机媒体信息。")?;
    if !media.is_empty() {
        write(MEDIA, &encode_section(&media)?)?;
    }
    write(ACCOUNTS, &encode_accounts(&account_store(data_dir)?)?)?;
    write(
        COMMENTS,
        &encode_section(&history.backup_sent_comments().map_err(|_| "无法读取历史评论。")?)?,
    )?;
    write(
        SEARCH,
        &encode_section(&history.backup_search_history().map_err(|_| "无法读取搜索记录。")?)?,
    )?;
    write(
        BLACKLIST,
        &encode_section(&history.backup_blacklist().map_err(|_| "无法读取本地黑名单。")?)?,
    )?;
    if let Some(bytes) = font {
        write(font::FILENAME, &bytes)?;
    }
    Ok(writer.finish().map_err(|_| WRITE_ERROR)?.into_inner())
}

fn encode_section(value: &impl Serialize) -> Result<Vec<u8>, String> {
    serde_json::to_vec(value).map_err(|_| "无法生成数据包条目。".to_owned())
}

#[cfg(test)]
mod tests {
    use crate::history::HistoryStore;

    use super::*;
    use crate::backup::{decode, encode as encode_backup};
    use app_core::{
        backup::{Format, PreparedImport, WebDavPrefs},
        history::SearchRecords,
    };

    #[derive(Default, Deserialize, Serialize)]
    #[serde(default)]
    struct Settings {
        webdav: WebDavPrefs,
    }

    impl BackupSettings for Settings {
        fn normalize_backup(&mut self) {}

        fn retain_webdav(&mut self, current: &Self) {
            self.webdav = current.webdav.clone();
        }

        fn reset_preferences(&self) -> Self {
            Self::default()
        }
    }

    #[test]
    fn archive_rejects_duplicate_names_and_stages_other_sections_when_search_is_corrupt() {
        let directory = tempfile::tempdir().unwrap();
        let settings = Settings::default();
        let mut encoded = encode_backup(Format::Archive, &settings, directory.path()).unwrap();
        let corrupt_name = b"accounts.json";
        let duplicate = b"settings.json";
        for index in 0..=encoded.len() - corrupt_name.len() {
            if &encoded[index..index + corrupt_name.len()] == corrupt_name {
                encoded[index..index + corrupt_name.len()].copy_from_slice(duplicate);
            }
        }
        assert!(decode::<Settings>(Format::Archive, &encoded).is_err());

        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        writer.start_file(MANIFEST, SimpleFileOptions::default()).unwrap();
        writer
            .write_all(
                &encode_section(&Manifest {
                    header: Header::new(Kind::Archive),
                    custom_font: false,
                })
                .unwrap(),
            )
            .unwrap();
        writer.start_file(SEARCH, SimpleFileOptions::default()).unwrap();
        writer.write_all(br#"["one","one"]"#).unwrap();
        writer.start_file(COMMENTS, SimpleFileOptions::default()).unwrap();
        writer.write_all(b"[]").unwrap();
        let encoded = writer.finish().unwrap().into_inner();

        let staged = decode(Format::Archive, &encoded).unwrap();
        assert!(staged.confirmation().contains("覆盖历史评论"));
        let report = staged.apply_at(&settings, directory.path());
        assert!(report.has_failures());
        assert!(report.message().contains("已恢复：历史评论"));
        assert!(report.message().contains("搜索记录恢复失败"));
    }

    #[test]
    fn settings_snapshot_keeps_history_preferences_and_omits_webdav_credentials() {
        let directory = tempfile::tempdir().unwrap();
        let settings = Settings {
            webdav: WebDavPrefs {
                address: "https://url-secret@example.com".to_owned(),
                username: "username-secret".to_owned(),
                password: "password-secret".to_owned(),
                directory: "directory-secret".to_owned(),
            },
        };
        let source = HistoryStore::open(directory.path().join("source.sqlite3")).unwrap();
        source.set_search_recording_enabled(false).unwrap();
        let encoded = SettingsSnapshot::capture(&settings, &source).unwrap().encode().unwrap();
        let contents = std::str::from_utf8(&encoded).unwrap();
        assert!(!contents.contains("webdav"));
        assert!(!contents.contains("-secret"));
        let snapshot = SettingsSnapshot::<Settings>::decode(&encoded).unwrap();
        let target = HistoryStore::open(directory.path().join("target.sqlite3")).unwrap();
        target.restore_preferences(&snapshot.preferences).unwrap();
        assert!(!target.search_recording_enabled().unwrap());
    }
}
