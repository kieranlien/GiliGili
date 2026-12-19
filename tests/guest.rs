use std::sync::Arc;
use app_core::{
    Repositories, Remote,
    accounts::{Accounts, Identity},
    history::History,
    feed::Feeds,
};

struct Profile(tempfile::TempDir);

impl Repositories for Profile {
    fn accounts(&self) -> Result<Box<dyn Accounts>, String> {
        Ok(Box::new(
            storage::accounts::AccountStore::open(self.0.path().join("accounts"))
                .map_err(|e| e.to_string())?,
        ))
    }
    fn history(&self) -> Result<Box<dyn History>, String> {
        Ok(Box::new(
            storage::history::HistoryStore::open(self.0.path().join("history"))
                .map_err(|e| e.to_string())?,
        ))
    }
}

#[test]
#[ignore = "requires a live Bilibili connection"]
fn guest_classics() {
    let profile = Arc::new(Profile(tempfile::tempdir().unwrap()));
    let mut api =
        adapter::connect(&Default::default(), storage::cache::Cache::open_or_memory(0)).unwrap();
    api.configure_guest(profile.clone());
    let result = api.classics(1, None);
    let guest = profile.accounts().unwrap().buvid(Identity::Guest).unwrap();
    eprintln!(
        "guest initialized: {}, b_nut present: {}",
        guest.is_some(),
        app_core::accounts::account_cookie(None, guest.as_ref())
            .is_some_and(|v| v.to_str().unwrap().contains("b_nut="))
    );
    assert!(!result.unwrap().cards.is_empty());
    assert!(guest.is_some());
}

#[test]
fn concurrent_guest_requests_preserve_custom_device() {
    use app_core::accounts::{Buvid, GuestBootstrap};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let profile = Profile(tempfile::tempdir().unwrap());
    let custom = Buvid::parse("custom-device").unwrap();
    profile
        .accounts()
        .unwrap()
        .set_buvid(Identity::Guest, Some(&custom))
        .unwrap();
    let bootstrap = GuestBootstrap::default();
    let calls = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..12 {
            scope.spawn(|| {
                let header = bootstrap
                    .cookie(&profile, |id| {
                        calls.fetch_add(1, Ordering::Relaxed);
                        Ok(id.unwrap().with_guest("ab+/=-", Some(123), 123).unwrap())
                    })
                    .unwrap()
                    .unwrap();
                assert_eq!(header, "buvid3=custom-device; buvid4=ab+/=-; b_nut=123");
            });
        }
    });
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert!(
        Buvid::parse("ok")
            .unwrap()
            .with_guest("x; SESSDATA=bad", None, 1)
            .is_none()
    );
}

#[test]
fn rejected_bootstrap_does_not_repeat_or_rotate() {
    use app_core::accounts::{Buvid, GuestBootstrap, AuthError};
    let profile = Profile(tempfile::tempdir().unwrap());
    let custom = Buvid::parse("manual").unwrap();
    profile
        .accounts()
        .unwrap()
        .set_buvid(Identity::Guest, Some(&custom))
        .unwrap();
    let bootstrap = GuestBootstrap::default();
    assert!(bootstrap.cookie(&profile, |_| Err(AuthError::RiskControl)).is_err());
    assert_eq!(bootstrap.cookie(&profile, |_| panic!()).unwrap().unwrap(), "buvid3=manual");
}
