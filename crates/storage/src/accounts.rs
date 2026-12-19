use std::{collections::HashSet, fmt, fs::OpenOptions, io, num::NonZeroU64, path::Path};

use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use app_core::accounts::{
    Account, AccountReader, Accounts, Buvid, Cookies, Identity, LoginAssignment, LoginMethod,
    LoginOutcome, LoginRequest, Purpose, Session,
};

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS accounts (
        mid TEXT PRIMARY KEY NOT NULL,
        name TEXT NOT NULL,
        method INTEGER NOT NULL CHECK (method IN (0, 1)),
        cookie TEXT NOT NULL,
        buvid TEXT
    );
    CREATE TABLE IF NOT EXISTS purposes (
        purpose INTEGER PRIMARY KEY CHECK (purpose BETWEEN 0 AND 3),
        mid TEXT REFERENCES accounts(mid) ON DELETE SET NULL
    );
    CREATE TABLE IF NOT EXISTS app_sessions (
        mid TEXT PRIMARY KEY NOT NULL REFERENCES accounts(mid) ON DELETE CASCADE,
        access_key TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS guest (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        buvid TEXT
    );
    INSERT OR IGNORE INTO purposes (purpose) VALUES (0), (1), (2), (3);
    INSERT OR IGNORE INTO guest (id) VALUES (1);
";

#[derive(Debug)]
pub enum StoreError {
    File(io::Error),
    Database(rusqlite::Error),
    UnknownAccount,
    InvalidData,
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File(_) => f.write_str("无法打开本地账号文件。"),
            Self::Database(_) => f.write_str("无法访问本地账号数据库。"),
            Self::UnknownAccount => f.write_str("该账号已从本地移除。"),
            Self::InvalidData => f.write_str("本地账号数据格式有误。"),
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::File(error) => Some(error),
            Self::Database(error) => Some(error),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for StoreError {
    fn from(error: rusqlite::Error) -> Self {
        match &error {
            rusqlite::Error::SqliteFailure(error, _)
                if error.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY =>
            {
                Self::UnknownAccount
            }
            _ => Self::Database(error),
        }
    }
}

pub struct AccountStore {
    connection: Connection,
}

impl AccountReader for AccountStore {
    fn selected(&self, purpose: Purpose) -> Result<Identity, String> {
        self.selected(purpose).map_err(|error| error.to_string())
    }

    fn session(&self, mid: NonZeroU64) -> Result<Option<Session>, String> {
        self.session(mid).map_err(|error| error.to_string())
    }

    fn buvid(&self, identity: Identity) -> Result<Option<Buvid>, String> {
        self.buvid(identity).map_err(|error| error.to_string())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(try_from = "AccountBackupData")]
pub struct AccountBackup(AccountBackupData);

#[derive(Deserialize, Serialize)]
struct AccountBackupData {
    accounts: Vec<SavedAccount>,
    purposes: [(Purpose, Option<NonZeroU64>); Purpose::ALL.len()],
    guest_buvid: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct SavedAccount {
    account: Account,
    #[serde(serialize_with = "encode_cookies", deserialize_with = "decode_cookies")]
    cookies: Cookies,
    access_key: Option<String>,
    buvid: Option<String>,
}

impl TryFrom<AccountBackupData> for AccountBackup {
    type Error = StoreError;

    fn try_from(data: AccountBackupData) -> Result<Self, Self::Error> {
        let mut accounts = HashSet::new();
        for entry in &data.accounts {
            if entry.account.name.trim().is_empty()
                || !accounts.insert(entry.account.mid)
                || entry.access_key.as_ref().is_some_and(|key| {
                    key.is_empty() || key.bytes().any(|byte| !byte.is_ascii_graphic())
                })
                || entry
                    .buvid
                    .as_deref()
                    .is_some_and(|value| Buvid::parse(value).is_none())
            {
                return Err(StoreError::InvalidData);
            }
        }
        let mut purposes = HashSet::new();
        for (purpose, mid) in data.purposes {
            if !purposes.insert(purpose) || mid.is_some_and(|mid| !accounts.contains(&mid)) {
                return Err(StoreError::InvalidData);
            }
        }
        if data
            .guest_buvid
            .as_deref()
            .is_some_and(|value| Buvid::from_stored(value).is_none())
        {
            return Err(StoreError::InvalidData);
        }
        Ok(Self(data))
    }
}

fn encode_cookies<S: Serializer>(cookies: &Cookies, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&cookies.encoded(None))
}

fn decode_cookies<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Cookies, D::Error> {
    Cookies::parse(&String::deserialize(deserializer)?)
        .ok_or_else(|| serde::de::Error::custom(StoreError::InvalidData))
}

impl AccountStore {
    pub const FILENAME: &str = "accounts.sqlite3";

    pub fn open_read_only(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        Ok(Self { connection })
    }

    pub fn in_memory() -> Result<Self, StoreError> {
        let connection = Connection::open_in_memory()?;
        connection.execute_batch(SCHEMA)?;
        Ok(Self { connection })
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let path = path.as_ref();
        open_private_file(path).map_err(StoreError::File)?;
        let mut connection = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        connection.execute_batch("PRAGMA foreign_keys = ON; PRAGMA secure_delete = ON;")?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute_batch(SCHEMA)?;
        transaction.commit()?;
        Ok(Self { connection })
    }

    pub fn accounts(&self) -> Result<Vec<Account>, StoreError> {
        let mut query = self
            .connection
            .prepare("SELECT mid, name, method FROM accounts ORDER BY length(mid), mid")?;
        query
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .map(|row| {
                let (mid, name, method): (String, String, i32) = row?;
                decode_account(mid, name, method)
            })
            .collect()
    }

    pub fn session(&self, mid: NonZeroU64) -> Result<Option<Session>, StoreError> {
        let row = self
            .connection
            .query_row(
                "SELECT name, method, cookie, access_key FROM accounts
                    LEFT JOIN app_sessions USING (mid) WHERE mid = ?",
                [mid.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get::<_, String>(2)?, row.get(3)?)),
            )
            .optional()?;
        row.map(|(name, method, cookie, access_key)| {
            Ok(Session::new(
                Account { mid, name, method: decode_method(method)? },
                Cookies::parse(&cookie).ok_or(StoreError::InvalidData)?,
                access_key,
            ))
        })
        .transpose()
    }

    pub fn selected(&self, purpose: Purpose) -> Result<Identity, StoreError> {
        let mid: Option<String> = self.connection.query_row(
            "SELECT mid FROM purposes WHERE purpose = ?",
            [purpose_id(purpose)],
            |row| row.get(0),
        )?;
        match mid {
            Some(mid) => Ok(Identity::Saved(mid.parse().map_err(|_| StoreError::InvalidData)?)),
            None => Ok(Identity::Guest),
        }
    }

    pub fn switch(&self, purpose: Purpose, identity: Identity) -> Result<(), StoreError> {
        self.connection.execute(
            "UPDATE purposes SET mid = ? WHERE purpose = ?",
            params![saved_mid(identity), purpose_id(purpose)],
        )?;
        Ok(())
    }

    pub fn backup(&self) -> Result<AccountBackup, StoreError> {
        let transaction = self.connection.unchecked_transaction()?;
        let accounts = {
            let mut statement = transaction.prepare(
                "SELECT mid, name, method, cookie, access_key, buvid
                 FROM accounts LEFT JOIN app_sessions USING (mid) ORDER BY length(mid), mid",
            )?;
            statement
                .query_map([], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get::<_, String>(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                })?
                .map(|row| {
                    let (mid, name, method, cookie, access_key, buvid) = row?;
                    Ok(SavedAccount {
                        account: decode_account(mid, name, method)?,
                        cookies: Cookies::parse(&cookie).ok_or(StoreError::InvalidData)?,
                        access_key,
                        buvid,
                    })
                })
                .collect::<Result<_, StoreError>>()?
        };
        let mut purposes = Purpose::ALL.map(|purpose| (purpose, None));
        for (purpose, mid) in &mut purposes {
            if let Identity::Saved(selected) = self.selected(*purpose)? {
                *mid = Some(selected);
            }
        }
        let guest_buvid = self.buvid(Identity::Guest)?.map(|id| id.stored());
        transaction.commit()?;
        AccountBackupData { accounts, purposes, guest_buvid }.try_into()
    }

    pub fn restore_backup(&mut self, backup: &AccountBackup) -> Result<(), StoreError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute("DELETE FROM accounts", [])?;
        for entry in &backup.0.accounts {
            save_session(&transaction, &entry.account, &entry.cookies, entry.access_key.as_deref())?;
            transaction.execute(
                "UPDATE accounts SET buvid = ?1 WHERE mid = ?2",
                params![entry.buvid, entry.account.mid.to_string()],
            )?;
        }
        for (purpose, mid) in backup.0.purposes {
            transaction.execute(
                "UPDATE purposes SET mid = ?1 WHERE purpose = ?2",
                params![mid.map(|mid| mid.to_string()), purpose_id(purpose)],
            )?;
        }
        transaction.execute("UPDATE guest SET buvid = ? WHERE id = 1", [&backup.0.guest_buvid])?;
        transaction.commit()?;
        Ok(())
    }

    pub fn forget(&self, mid: NonZeroU64) -> Result<bool, StoreError> {
        let removed = self
            .connection
            .execute("DELETE FROM accounts WHERE mid = ?", [mid.to_string()])?;
        Ok(removed != 0)
    }

    pub fn forget_session(&self, session: &Session) -> Result<bool, StoreError> {
        let removed = self.connection.execute(
            "DELETE FROM accounts WHERE mid = ? AND cookie = ?",
            params![session.account().mid.to_string(), session.cookies().encoded(None)],
        )?;
        Ok(removed != 0)
    }

    pub fn buvid(&self, identity: Identity) -> Result<Option<Buvid>, StoreError> {
        let value: Option<String> = match identity {
            Identity::Guest => {
                self.connection
                    .query_row("SELECT buvid FROM guest WHERE id = 1", [], |row| row.get(0))?
            }
            Identity::Saved(mid) => self
                .connection
                .query_row("SELECT buvid FROM accounts WHERE mid = ?", [mid.to_string()], |row| {
                    row.get(0)
                })
                .optional()?
                .ok_or(StoreError::UnknownAccount)?,
        };
        value
            .map(|value| {
                (if identity == Identity::Guest {
                    Buvid::from_stored(&value)
                } else {
                    Buvid::parse(&value)
                })
                .ok_or(StoreError::InvalidData)
            })
            .transpose()
    }

    pub fn set_buvid(&self, identity: Identity, value: Option<&Buvid>) -> Result<(), StoreError> {
        let value = value.map(|id| {
            if identity == Identity::Guest {
                id.stored()
            } else {
                id.as_str().to_owned()
            }
        });
        let updated = match identity {
            Identity::Guest => self
                .connection
                .execute("UPDATE guest SET buvid = ? WHERE id = 1", [value])?,
            Identity::Saved(mid) => self.connection.execute(
                "UPDATE accounts SET buvid = ? WHERE mid = ?",
                params![value, mid.to_string()],
            )?,
        };
        if updated == 0 {
            return Err(StoreError::UnknownAccount);
        }
        Ok(())
    }
}

fn set_all_purposes(connection: &Connection, identity: Identity) -> Result<(), StoreError> {
    connection.execute("UPDATE purposes SET mid = ?", [saved_mid(identity)])?;
    Ok(())
}

fn save_session(
    connection: &Connection,
    account: &Account,
    cookies: &Cookies,
    access_key: Option<&str>,
) -> Result<(), StoreError> {
    let mid = account.mid.to_string();
    connection.execute(
        "INSERT INTO accounts (mid, name, method, cookie)
            VALUES (?1, ?2, ?3, ?4)
            ON CONFLICT (mid) DO UPDATE SET
                name = excluded.name, method = excluded.method, cookie = excluded.cookie",
        params![mid, account.name, method_id(account.method), cookies.encoded(None)],
    )?;
    if let Some(access_key) = access_key {
        connection.execute(
            "INSERT INTO app_sessions (mid, access_key) VALUES (?1, ?2)
                ON CONFLICT (mid) DO UPDATE SET access_key = excluded.access_key",
            params![mid, access_key],
        )?;
    } else {
        connection.execute("DELETE FROM app_sessions WHERE mid = ?", [mid])?;
    }
    Ok(())
}

fn open_private_file(path: &Path) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

        let file = options.mode(0o600).open(path)?;
        let permissions = file.metadata()?.permissions();
        if permissions.mode() & 0o777 != 0o600 {
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
    }
    #[cfg(not(unix))]
    options.open(path)?;
    Ok(())
}

fn decode_account(mid: String, name: String, method: i32) -> Result<Account, StoreError> {
    Ok(Account {
        mid: mid.parse().map_err(|_| StoreError::InvalidData)?,
        name,
        method: decode_method(method)?,
    })
}

fn decode_method(method: i32) -> Result<LoginMethod, StoreError> {
    match method {
        0 => Ok(LoginMethod::App),
        1 => Ok(LoginMethod::Cookie),
        _ => Err(StoreError::InvalidData),
    }
}

fn method_id(method: LoginMethod) -> i32 {
    match method {
        LoginMethod::App => 0,
        LoginMethod::Cookie => 1,
    }
}

fn purpose_id(purpose: Purpose) -> i32 {
    match purpose {
        Purpose::Main => 0,
        Purpose::History => 1,
        Purpose::Recommendations => 2,
        Purpose::Playback => 3,
    }
}

fn saved_mid(identity: Identity) -> Option<String> {
    match identity {
        Identity::Guest => None,
        Identity::Saved(mid) => Some(mid.to_string()),
    }
}

pub(crate) fn account_repository() -> Result<Box<dyn Accounts>, String> {
    let path = crate::paths::data_dir()?.join(AccountStore::FILENAME);
    AccountStore::open(path)
        .map(|store| Box::new(store) as Box<dyn Accounts>)
        .map_err(|error| error.to_string())
}

impl Accounts for AccountStore {
    fn accounts(&self) -> Result<Vec<Account>, String> {
        Self::accounts(self).map_err(|error| error.to_string())
    }

    fn assign(&self, purposes: &[Purpose], identity: Identity) -> Result<(), String> {
        let transaction = self
            .connection
            .unchecked_transaction()
            .map_err(|error| error.to_string())?;
        for &purpose in purposes {
            self.switch(purpose, identity).map_err(|error| error.to_string())?;
        }
        transaction.commit().map_err(|error| error.to_string())
    }

    fn preview_login(&self, request: LoginRequest) -> Result<LoginAssignment, String> {
        request.assignment(self, || {
            self.connection
                .query_row("SELECT NOT EXISTS (SELECT 1 FROM accounts)", [], |row| row.get(0))
                .map_err(|error| StoreError::from(error).to_string())
        })
    }

    fn login(&self, request: LoginRequest, session: &Session) -> Result<LoginOutcome, String> {
        let database_error = |error| StoreError::from(error).to_string();
        let transaction = Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)
            .map_err(database_error)?;
        request.validate_session(self, session)?;
        let assignment = self.preview_login(request)?;
        save_session(&transaction, session.account(), session.cookies(), session.access_key())
            .map_err(|error| error.to_string())?;
        let identity = Identity::Saved(session.account().mid);
        match assignment {
            LoginAssignment::Preserve => Ok(()),
            LoginAssignment::All => set_all_purposes(&transaction, identity),
            LoginAssignment::GuestPurpose(purpose) => self.switch(purpose, identity),
        }
        .map_err(|error| error.to_string())?;
        transaction.commit().map_err(database_error)?;
        Ok(LoginOutcome {
            bound_guest_history: assignment.binds_guest_history(),
        })
    }

    fn forget(&self, mid: NonZeroU64) -> Result<bool, String> {
        Self::forget(self, mid).map_err(|error| error.to_string())
    }

    fn forget_session(&self, session: &Session) -> Result<bool, String> {
        Self::forget_session(self, session).map_err(|error| error.to_string())
    }

    fn initialize_guest(&self, previous: Option<&Buvid>, next: &Buvid) -> Result<bool, String> {
        self.connection
            .execute(
                "UPDATE guest SET buvid=? WHERE id=1 AND buvid IS ?",
                params![next.stored(), previous.map(Buvid::stored)],
            )
            .map(|n| n == 1)
            .map_err(|e| e.to_string())
    }

    fn set_buvid(&self, identity: Identity, value: Option<&Buvid>) -> Result<(), String> {
        Self::set_buvid(self, identity, value).map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use app_core::accounts::{AccountScope, AccountSelection, LoginTarget, PlaybackAccount};

    #[test]
    fn read_only_playback_selection_cannot_change_the_saved_account() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(AccountStore::FILENAME);
        let source = AccountStore::open(&path).unwrap();
        source.login(LoginRequest::Add, &qr_session(1)).unwrap();
        let view = AccountStore::open_read_only(&path).unwrap();
        let selection =
            AccountSelection::read(&view, Purpose::Playback, AccountScope::SavedOnly).unwrap();
        assert!(view.switch(Purpose::Playback, Identity::Guest).is_err());
        let temporary = AccountStore::in_memory().unwrap();
        temporary.login(LoginRequest::Add, &selection.session.unwrap()).unwrap();
        temporary.switch(Purpose::Playback, Identity::Guest).unwrap();
        assert_eq!(source.selected(Purpose::Playback).unwrap(), selection.identity);
    }

    #[test]
    fn guest_history_and_playback_survive_restart_without_using_main_credentials() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(AccountStore::FILENAME);
        let store = AccountStore::open(&path).unwrap();
        let first = qr_session(1);
        store.login(LoginRequest::Add, &first).unwrap();
        let main = Identity::Saved(first.account().mid);
        store.select_identity(Some(Purpose::History), Identity::Guest).unwrap();
        assert_eq!(store.selected(Purpose::Playback).unwrap(), main);
        store.select_identity(Some(Purpose::Playback), Identity::Guest).unwrap();
        drop(store);

        let store = AccountStore::open(&path).unwrap();
        assert_eq!(store.selected(Purpose::Main).unwrap(), main);
        assert_eq!(store.selected(Purpose::Recommendations).unwrap(), main);
        let history = AccountSelection::read(&store, Purpose::History, AccountScope::SavedOnly).unwrap();
        assert_eq!(history.identity, Identity::Guest);
        assert!(history.session.is_none());
        let playback =
            AccountSelection::read(&store, Purpose::Playback, AccountScope::IncludeGuest).unwrap();
        assert_eq!(playback.identity, Identity::Guest);
        let account = PlaybackAccount::from_session(playback.session, playback.buvid);
        assert!(!account.authenticated);
        assert!(account.cookie.is_none());
    }

    #[test]
    fn promoting_an_account_moves_only_following_purposes() {
        let directory = tempfile::tempdir().unwrap();
        let store = AccountStore::open(directory.path().join("accounts.sqlite3")).unwrap();
        for mid in 1..=3 {
            store.login(LoginRequest::Add, &qr_session(mid)).unwrap();
        }
        let playback = Identity::Saved(qr_session(2).account().mid);
        let main = Identity::Saved(qr_session(3).account().mid);
        store
            .select_identity(Some(Purpose::Recommendations), Identity::Guest)
            .unwrap();
        store.select_identity(Some(Purpose::Playback), playback).unwrap();
        let changed = store.select_identity(Some(Purpose::Main), main).unwrap();
        assert_eq!(changed, [Purpose::Main, Purpose::History]);
        assert_eq!(store.selected(Purpose::History).unwrap(), main);
        assert_eq!(store.selected(Purpose::Main).unwrap(), main);
        assert_eq!(store.selected(Purpose::Recommendations).unwrap(), Identity::Guest);
        assert_eq!(store.selected(Purpose::Playback).unwrap(), playback);
    }

    #[test]
    fn first_qr_login_assigns_all_purposes_and_later_logins_preserve_choices() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("accounts.sqlite3");
        let store = AccountStore::open(&path).unwrap();
        let first = qr_session(1);
        let add = LoginRequest::Add;
        assert!(store.preview_login(add).unwrap().binds_guest_history());
        assert!(store.login(add, &first).unwrap().bound_guest_history);
        drop(store);

        let store = AccountStore::open(&path).unwrap();
        let identity = Identity::Saved(first.account().mid);
        for purpose in Purpose::ALL {
            assert_eq!(store.selected(purpose).unwrap(), identity, "{purpose:?}");
        }
        let selection =
            AccountSelection::read(&store, Purpose::Playback, AccountScope::IncludeGuest).unwrap();
        let playback = PlaybackAccount::from_session(selection.session, selection.buvid);
        assert!(playback.authenticated);
        assert_eq!(playback.cookie.unwrap(), "SESSDATA=qr-cookie");

        let second = qr_session(2);
        assert!(!store.login(add, &second).unwrap().bound_guest_history);
        let other = Identity::Saved(second.account().mid);
        store.switch(Purpose::Recommendations, Identity::Guest).unwrap();
        store.switch(Purpose::Playback, other).unwrap();
        assert_eq!(store.selected(Purpose::History).unwrap(), identity);
        store.switch(Purpose::History, Identity::Guest).unwrap();
        assert!(!store.preview_login(add).unwrap().binds_guest_history());
        assert!(!store.login(add, &first).unwrap().bound_guest_history);
        assert!(!store.login(add, &qr_session(3)).unwrap().bound_guest_history);
        assert_eq!(store.selected(Purpose::Recommendations).unwrap(), Identity::Guest);
        assert_eq!(store.selected(Purpose::Playback).unwrap(), other);
        assert_eq!(store.selected(Purpose::Main).unwrap(), identity);
        assert_eq!(store.selected(Purpose::History).unwrap(), Identity::Guest);
    }

    #[test]
    fn first_qr_login_from_a_guest_page_also_assigns_all_purposes() {
        let directory = tempfile::tempdir().unwrap();
        let store = AccountStore::open(directory.path().join("accounts.sqlite3")).unwrap();
        let first = qr_session(1);
        let request = LoginRequest::ForPurpose(LoginTarget::for_account(Purpose::Recommendations, None));
        assert!(store.preview_login(request).unwrap().binds_guest_history());
        assert!(store.login(request, &first).unwrap().bound_guest_history);

        let identity = Identity::Saved(first.account().mid);
        for purpose in Purpose::ALL {
            assert_eq!(store.selected(purpose).unwrap(), identity, "{purpose:?}");
        }
    }

    #[test]
    fn guest_history_login_only_assigns_history_and_rejects_a_stale_target() {
        let directory = tempfile::tempdir().unwrap();
        let store = AccountStore::open(directory.path().join("accounts.sqlite3")).unwrap();
        let first = qr_session(1);
        let first_identity = Identity::Saved(first.account().mid);
        store.login(LoginRequest::Add, &first).unwrap();
        store.switch(Purpose::History, Identity::Guest).unwrap();
        let request = LoginRequest::ForPurpose(LoginTarget::for_account(Purpose::History, None));
        assert!(store.preview_login(request).unwrap().binds_guest_history());

        let second = qr_session(2);
        assert!(store.login(request, &second).unwrap().bound_guest_history);
        assert_eq!(
            store.selected(Purpose::History).unwrap(),
            Identity::Saved(second.account().mid)
        );
        for purpose in [Purpose::Main, Purpose::Recommendations, Purpose::Playback] {
            assert_eq!(store.selected(purpose).unwrap(), first_identity, "{purpose:?}");
        }

        let third = qr_session(3);
        assert!(store.preview_login(request).is_err());
        assert_eq!(
            store.login(request, &third).unwrap_err(),
            "账号用途已切换，请返回原页面重试。"
        );
        assert!(store.session(third.account().mid).unwrap().is_none());
    }

    #[test]
    fn forgetting_history_account_does_not_fall_back_to_another_saved_account() {
        let directory = tempfile::tempdir().unwrap();
        let store = AccountStore::open(directory.path().join("accounts.sqlite3")).unwrap();
        let history = qr_session(1);
        let other = qr_session(2);
        let history_uid = history.account().mid;
        let other_identity = Identity::Saved(other.account().mid);
        store.login(LoginRequest::Add, &history).unwrap();
        store.login(LoginRequest::Add, &other).unwrap();
        set_all_purposes(&store.connection, other_identity).unwrap();
        store.switch(Purpose::History, Identity::Saved(history_uid)).unwrap();

        assert!(store.forget(history_uid).unwrap());
        assert_eq!(store.selected(Purpose::History).unwrap(), Identity::Guest);
        assert_eq!(store.selected(Purpose::Main).unwrap(), other_identity);
        assert_eq!(store.accounts().unwrap(), [other.account().clone()]);
    }

    #[test]
    fn account_backup_replaces_sessions_and_keeps_purpose_selection() {
        let directory = tempfile::tempdir().unwrap();
        let source = AccountStore::open(directory.path().join("source.sqlite3")).unwrap();
        let mut target = AccountStore::open(directory.path().join("target.sqlite3")).unwrap();
        let account = Session::new(
            Account {
                mid: u64::MAX.try_into().unwrap(),
                name: "saved".to_owned(),
                method: LoginMethod::App,
            },
            Cookies::parse("SESSDATA=saved-cookie").unwrap(),
            Some("app-token".to_owned()),
        );
        let identity = Identity::Saved(account.account().mid);
        let device = Buvid::parse("device-id").unwrap();
        source.login(LoginRequest::Add, &account).unwrap();
        source.switch(Purpose::Playback, Identity::Guest).unwrap();
        source.set_buvid(identity, Some(&device)).unwrap();
        let guest = Buvid::parse("custom")
            .unwrap()
            .with_guest("fourth-id", Some(12345), 12346)
            .unwrap();
        source.set_buvid(Identity::Guest, Some(&guest)).unwrap();
        target
            .login(LoginRequest::Add, &session(2, "old", "old-cookie"))
            .unwrap();

        let encoded = serde_json::to_vec(&source.backup().unwrap()).unwrap();
        let backup = serde_json::from_slice(&encoded).unwrap();
        target.restore_backup(&backup).unwrap();
        let restored = target.buvid(Identity::Guest).unwrap().unwrap();
        assert_eq!(restored, guest);
        assert_eq!(
            app_core::accounts::account_cookie(None, Some(&restored)).unwrap(),
            "buvid3=custom; buvid4=fourth-id; b_nut=12345"
        );
        assert_eq!(target.accounts().unwrap(), [account.account().clone()]);
        assert_eq!(target.selected(Purpose::Main).unwrap(), identity);
        assert_eq!(target.selected(Purpose::Playback).unwrap(), Identity::Guest);
        assert_eq!(target.buvid(identity).unwrap(), Some(device));
        let restored = target.session(account.account().mid).unwrap().unwrap();
        assert_eq!(restored.cookie_header(None), "SESSDATA=saved-cookie");
        assert_eq!(restored.access_key(), Some("app-token"));
    }

    #[test]
    fn account_roles_and_buvid_survive_reopen_and_reauthentication() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("accounts.sqlite");
        let store = AccountStore::open(&path).unwrap();
        let account = session(u64::MAX, "original", "one");
        let previous_session = account.clone();
        let second = session(8, "second", "two");
        let identity = Identity::Saved(account.account().mid);
        let other = Identity::Saved(second.account().mid);
        for purpose in Purpose::ALL {
            assert_eq!(store.selected(purpose).unwrap(), Identity::Guest);
        }
        store.login(LoginRequest::Add, &account).unwrap();
        store.login(LoginRequest::Add, &second).unwrap();
        set_all_purposes(&store.connection, identity).unwrap();
        store.switch(Purpose::Recommendations, Identity::Guest).unwrap();
        store.switch(Purpose::Playback, other).unwrap();
        let device = Buvid::parse("saved-id").unwrap();
        let guest_device = Buvid::parse("guest-id").unwrap();
        store.set_buvid(identity, Some(&device)).unwrap();
        store.set_buvid(Identity::Guest, Some(&guest_device)).unwrap();
        let account = session(u64::MAX, "renamed", "new");
        let refresh = LoginRequest::Refresh(account.account().mid);
        let purpose = |purpose| {
            LoginRequest::ForPurpose(LoginTarget::for_account(purpose, Some(account.account().mid)))
        };
        for request in [refresh, purpose(Purpose::Main)] {
            assert_eq!(
                store.login(request, &second).unwrap_err(),
                format!("请登录原账号 UID {}。", account.account().mid)
            );
        }
        assert_eq!(
            store.login(purpose(Purpose::Playback), &account).unwrap_err(),
            "账号用途已切换，请返回原页面重试。"
        );
        assert!(!store.preview_login(refresh).unwrap().binds_guest_history());
        assert!(!store.login(refresh, &account).unwrap().bound_guest_history);
        assert!(
            !store
                .login(purpose(Purpose::Main), &account)
                .unwrap()
                .bound_guest_history
        );
        drop(store);

        let store = AccountStore::open(&path).unwrap();
        assert_eq!(
            store.accounts().unwrap(),
            vec![second.account().clone(), account.account().clone()]
        );
        assert_eq!(
            store
                .session(account.account().mid)
                .unwrap()
                .unwrap()
                .cookie_header(None),
            "SESSDATA=new"
        );
        assert_eq!(store.buvid(identity).unwrap(), Some(device));
        assert_eq!(store.buvid(Identity::Guest).unwrap(), Some(guest_device));
        assert_eq!(store.selected(Purpose::Main).unwrap(), identity);
        assert!(matches!(
            set_all_purposes(&store.connection, Identity::Saved(99.try_into().unwrap())),
            Err(StoreError::UnknownAccount)
        ));
        assert_eq!(store.selected(Purpose::Main).unwrap(), identity);
        assert!(!store.forget_session(&previous_session).unwrap());
        assert_eq!(store.selected(Purpose::Main).unwrap(), identity);
        assert!(store.forget_session(&account).unwrap());
        assert_eq!(
            store.login(refresh, &account).unwrap_err(),
            "此账号已移除，请使用「添加账号」重新登录。"
        );
        for purpose in [Purpose::Main, Purpose::History, Purpose::Recommendations] {
            assert_eq!(store.selected(purpose).unwrap(), Identity::Guest);
        }
        assert_eq!(store.selected(Purpose::Playback).unwrap(), other);
        assert_eq!(store.accounts().unwrap(), vec![second.account().clone()]);
        assert!(store.forget(second.account().mid).unwrap());
        assert_eq!(store.selected(Purpose::Playback).unwrap(), Identity::Guest);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    fn qr_session(mid: u64) -> Session {
        Session::new(
            Account {
                mid: mid.try_into().unwrap(),
                name: format!("account-{mid}"),
                method: LoginMethod::App,
            },
            Cookies::parse("SESSDATA=qr-cookie").unwrap(),
            Some("app-token".to_owned()),
        )
    }

    fn session(mid: u64, name: &str, value: &str) -> Session {
        Session::new(
            Account {
                mid: mid.try_into().unwrap(),
                name: name.to_owned(),
                method: LoginMethod::Cookie,
            },
            Cookies::parse(&format!("SESSDATA={value}")).unwrap(),
            None,
        )
    }
}
