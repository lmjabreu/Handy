//! Tells the user about a new version while Handy runs in the background.
//!
//! The update check in the window only runs at launch and shows its result in
//! the footer, which nobody sees when Handy starts hidden and runs for days.
//! This checks a few times a day and posts one macOS notification per version:
//!
//! - this build's own releases, through the updater. Clicking opens Handy,
//!   where the footer installs it.
//! - upstream's releases, for whoever merges them into this build. Clicking
//!   opens a Claude session in the folder that holds the build scripts, with
//!   the prompt filled in. Handy never installs these: an upstream build would
//!   replace this one. Off until that folder is set:
//!   `defaults write com.pais.handy UpstreamUpdateFolder <folder>`

use semver::{BuildMetadata, Prerelease, Version};

const UPSTREAM_MANIFEST: &str =
    "https://github.com/cjpais/Handy/releases/latest/download/latest.json";
const FORK_ID: &str = "handy.update.build:";
const UPSTREAM_ID: &str = "handy.update.upstream:";

/// What a notification is about. Its identifier carries this, so a click
/// still works after Handy was restarted.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Update {
    Build(Version),
    Upstream(Version),
}

impl Update {
    fn id(&self) -> String {
        match self {
            Update::Build(version) => format!("{FORK_ID}{version}"),
            Update::Upstream(version) => format!("{UPSTREAM_ID}{version}"),
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        if let Some(version) = id.strip_prefix(FORK_ID) {
            return Version::parse(version).ok().map(Update::Build);
        }
        let version = id.strip_prefix(UPSTREAM_ID)?;
        Version::parse(version).ok().map(Update::Upstream)
    }
}

/// The upstream version a build is based on: `0.10.3-island.…` is `0.10.3`.
fn base(version: &Version) -> Version {
    Version {
        pre: Prerelease::EMPTY,
        build: BuildMetadata::EMPTY,
        ..version.clone()
    }
}

/// The version in upstream's `latest.json`, when it's newer than what this
/// build has, or than the build update already on offer. An unreadable
/// manifest is an error, so it can't pass for "up to date".
fn newer_upstream(
    manifest: &str,
    current: &Version,
    offered: Option<&Version>,
) -> Result<Option<Version>, String> {
    let manifest: serde_json::Value = serde_json::from_str(manifest).map_err(|e| e.to_string())?;
    let version = manifest["version"].as_str().ok_or("no version in it")?;
    let version = Version::parse(version.trim_start_matches('v')).map_err(|e| e.to_string())?;
    let have = offered.map_or(base(current), |offered| base(offered).max(base(current)));
    Ok((version.pre.is_empty() && base(&version) > have).then(|| base(&version)))
}

/// Opens a new session in Claude's app. It fills the prompt in and asks to
/// confirm the folder; the user sends it.
fn claude_session_url(version: &Version, folder: &str) -> String {
    let prompt = format!(
        "Upstream Handy v{version} is out. Follow \"Updating from a Claude session\" in README.md \
         to prepare our build, and ask me before you install or publish it."
    );
    let mut url = reqwest::Url::parse("claude://code/new").expect("constant URL");
    url.set_query(Some(&format!(
        "q={}&folder={}",
        encode(&prompt),
        encode(folder)
    )));
    url.into()
}

/// Percent-encodes everything but unreserved characters. `Url`'s own query
/// pairs write spaces as `+`, which not every app reads back as a space.
fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(target_os = "macos")]
pub use macos::init;

#[cfg(not(target_os = "macos"))]
pub fn init(_app: &tauri::AppHandle) {}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use crate::settings;
    use block2::{DynBlock, RcBlock};
    use log::{debug, info, warn};
    use objc2::rc::Retained;
    use objc2::runtime::{Bool, NSObjectProtocol, ProtocolObject};
    use objc2::{define_class, msg_send, AnyThread, DefinedClass};
    use objc2_foundation::{NSBundle, NSError, NSObject, NSString, NSUserDefaults};
    use objc2_user_notifications::{
        UNAuthorizationOptions, UNMutableNotificationContent, UNNotification,
        UNNotificationPresentationOptions, UNNotificationRequest, UNNotificationResponse,
        UNNotificationSound, UNUserNotificationCenter, UNUserNotificationCenterDelegate,
    };
    use std::sync::Mutex;
    use std::time::{Duration, SystemTime};
    use tauri::{AppHandle, Emitter, Listener, Manager};
    use tauri_plugin_opener::OpenerExt;
    use tauri_plugin_updater::UpdaterExt;

    const FOLDER_KEY: &str = "UpstreamUpdateFolder";
    const NOTIFIED_BUILD_KEY: &str = "UpdateNotifiedBuild";
    const NOTIFIED_UPSTREAM_KEY: &str = "UpdateNotifiedUpstream";
    /// Points the upstream check at another manifest, to test it.
    const MANIFEST_ENV: &str = "HANDY_UPSTREAM_MANIFEST";
    const FIRST_CHECK: Duration = Duration::from_secs(30);
    const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
    /// Sleeping pauses the timer, so look at the clock more often than that.
    const TICK: Duration = Duration::from_secs(15 * 60);

    /// Upstream's version for the footer, once a check found a newer one.
    #[derive(Default)]
    struct Upstream(Mutex<Option<Version>>);

    pub fn init(app: &AppHandle) {
        app.manage(Upstream::default());

        // The window asks when it loads, and hears about later changes.
        let handle = app.clone();
        app.listen("upstream-update-request", move |_| emit_upstream(&handle));
        let handle = app.clone();
        app.listen("upstream-update-open", move |_| {
            if let Some(version) = found_upstream(&handle) {
                open(&handle, &Update::Upstream(version));
            }
        });

        // Outside an app bundle (`cargo run`) the notification center throws.
        if NSBundle::mainBundle().bundleIdentifier().is_none() {
            debug!("Update notices are off: not running from an app bundle");
            return;
        }
        // Set before launch finishes, to get the click that launched Handy.
        // The center holds its delegate weakly, and it's needed until exit.
        let delegate = Delegate::new(app.clone());
        UNUserNotificationCenter::currentNotificationCenter()
            .setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        std::mem::forget(delegate);

        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(FIRST_CHECK).await;
            let mut last: Option<SystemTime> = None;
            loop {
                let due = last.is_none_or(|at| at.elapsed().map_or(true, |e| e >= CHECK_EVERY));
                if due && check(&app).await {
                    last = Some(SystemTime::now());
                }
                tokio::time::sleep(TICK).await;
            }
        });
    }

    /// Returns whether everything could be checked; if not, the next tick
    /// tries again.
    async fn check(app: &AppHandle) -> bool {
        if !settings::update_checks_effectively_enabled(&settings::get_settings(app)) {
            return true;
        }
        let current = app.package_info().version.clone();
        let mut complete = true;
        let mut news = Vec::new();

        let build = match app.updater() {
            Ok(updater) => match updater.check().await {
                Ok(update) => update.and_then(|u| Version::parse(&u.version).ok()),
                Err(e) => {
                    warn!("Couldn't check for a new build: {e}");
                    complete = false;
                    None
                }
            },
            Err(e) => {
                warn!("Couldn't check for a new build: {e}");
                complete = false;
                None
            }
        };
        if let Some(version) = &build {
            info!("New build available: {version}");
            // The footer only checks at launch, so have it look again.
            let _ = app.emit("check-for-updates", ());
            news.push(Update::Build(version.clone()));
        }

        if update_folder().is_some() {
            match fetch_upstream(&current, build.as_ref()).await {
                Ok(found) => {
                    match &found {
                        Some(version) => info!("New upstream version: {version}"),
                        None => debug!("Upstream has nothing newer than {current}"),
                    }
                    *app.state::<Upstream>().0.lock().unwrap() = found.clone();
                    emit_upstream(app);
                    news.extend(found.map(Update::Upstream));
                }
                Err(e) => {
                    warn!("Couldn't check upstream for a new version: {e}");
                    complete = false;
                }
            }
        }
        notify(news);
        complete
    }

    async fn fetch_upstream(
        current: &Version,
        offered: Option<&Version>,
    ) -> Result<Option<Version>, String> {
        let url = std::env::var(MANIFEST_ENV).unwrap_or_else(|_| UPSTREAM_MANIFEST.into());
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| e.to_string())?;
        let response = client.get(url).send().await.map_err(|e| e.to_string())?;
        let response = response.error_for_status().map_err(|e| e.to_string())?;
        let manifest = response.text().await.map_err(|e| e.to_string())?;
        newer_upstream(&manifest, current, offered)
    }

    fn found_upstream(app: &AppHandle) -> Option<Version> {
        app.state::<Upstream>().0.lock().unwrap().clone()
    }

    fn emit_upstream(app: &AppHandle) {
        let version = found_upstream(app).map(|v| v.to_string());
        let _ = app.emit("upstream-update", version);
    }

    fn default(key: &str) -> Option<String> {
        NSUserDefaults::standardUserDefaults()
            .stringForKey(&NSString::from_str(key))
            .map(|value| value.to_string())
    }

    fn set_default(key: &str, value: &str) {
        let value = NSString::from_str(value);
        // SAFETY: a string is a property list value.
        unsafe {
            NSUserDefaults::standardUserDefaults()
                .setObject_forKey(Some(&value), &NSString::from_str(key))
        };
    }

    fn update_folder() -> Option<String> {
        default(FOLDER_KEY).filter(|folder| std::path::Path::new(folder).is_dir())
    }

    /// Posts what wasn't posted before. macOS refuses a second permission
    /// request while its prompt is open, so this asks once for all of them.
    fn notify(mut news: Vec<Update>) {
        news.retain(|update| default(notified_key(update)) != Some(update.id()));
        if news.is_empty() {
            return;
        }
        let granted = RcBlock::new(move |granted: Bool, _error: *mut NSError| {
            if granted.as_bool() {
                news.iter().for_each(post);
            } else {
                warn!("Notifications are off for Handy, so new versions only show in its window");
            }
        });
        UNUserNotificationCenter::currentNotificationCenter()
            .requestAuthorizationWithOptions_completionHandler(
                UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
                &granted,
            );
    }

    fn notified_key(update: &Update) -> &'static str {
        match update {
            Update::Build(_) => NOTIFIED_BUILD_KEY,
            Update::Upstream(_) => NOTIFIED_UPSTREAM_KEY,
        }
    }

    /// Counts as posted only once macOS took it, so allowing notifications
    /// later still brings it.
    fn post(update: &Update) {
        let (title, body): (String, String) = match update {
            Update::Build(version) => (
                "A new build of Handy is ready".into(),
                format!("Click to open Handy and update to {version}."),
            ),
            Update::Upstream(version) => (
                format!("Handy v{version} is out upstream"),
                "Click to start a Claude session that prepares our build.".into(),
            ),
        };
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(&title));
        content.setBody(&NSString::from_str(&body));
        content.setSound(Some(&UNNotificationSound::defaultSound()));
        let (id, key) = (update.id(), notified_key(update));
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSString::from_str(&id),
            &content,
            None,
        );
        let posted = RcBlock::new(move |error: *mut NSError| {
            // SAFETY: null, or an error that outlives this call.
            match unsafe { error.as_ref() } {
                Some(error) => warn!("Couldn't show {id}: {error}"),
                None => {
                    info!("Showed the notification {id}");
                    set_default(key, &id);
                }
            }
        });
        UNUserNotificationCenter::currentNotificationCenter()
            .addNotificationRequest_withCompletionHandler(&request, Some(&posted));
    }

    fn open(app: &AppHandle, update: &Update) {
        match update {
            Update::Build(_) => {
                crate::show_main_window(app);
                let _ = app.emit("check-for-updates", ());
            }
            Update::Upstream(version) => {
                let Some(folder) = update_folder() else {
                    warn!("{FOLDER_KEY} isn't set to a folder, so there's no session to open");
                    return;
                };
                let url = claude_session_url(version, &folder);
                match app.opener().open_url(url, None::<&str>) {
                    Ok(()) => info!("Opened a Claude session for upstream v{version}"),
                    Err(e) => warn!("Couldn't open Claude: {e}"),
                }
            }
        }
    }

    define_class!(
        // SAFETY: NSObject has no subclassing requirements, and AppHandle can
        // be used from any thread.
        #[unsafe(super(NSObject))]
        #[name = "HandyUpdateNoticeDelegate"]
        #[ivars = AppHandle]
        struct Delegate;

        unsafe impl NSObjectProtocol for Delegate {}

        unsafe impl UNUserNotificationCenterDelegate for Delegate {
            // Without this, macOS shows nothing while Handy is in front.
            #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
            fn will_present(
                &self,
                _center: &UNUserNotificationCenter,
                _notification: &UNNotification,
                done: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
            ) {
                done.call((UNNotificationPresentationOptions::Banner
                    | UNNotificationPresentationOptions::List
                    | UNNotificationPresentationOptions::Sound,));
            }

            #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
            fn did_receive(
                &self,
                _center: &UNUserNotificationCenter,
                response: &UNNotificationResponse,
                done: &DynBlock<dyn Fn()>,
            ) {
                let id = response.notification().request().identifier().to_string();
                match Update::from_id(&id) {
                    Some(update) => open(self.ivars(), &update),
                    None => warn!("Clicked an unknown notification: {id}"),
                }
                done.call(());
            }
        }
    );

    impl Delegate {
        fn new(app: AppHandle) -> Retained<Self> {
            let this = Self::alloc().set_ivars(app);
            unsafe { msg_send![super(this), init] }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(version: &str) -> Version {
        Version::parse(version).unwrap()
    }

    fn upstream(manifest: &str, current: &str, offered: Option<&str>) -> Option<String> {
        newer_upstream(manifest, &v(current), offered.map(v).as_ref())
            .unwrap()
            .map(|version| version.to_string())
    }

    #[test]
    fn a_newer_upstream_version_is_found() {
        let island = "0.10.3-island.202612231433";
        assert_eq!(
            upstream(r#"{"version":"0.10.4"}"#, island, None),
            Some("0.10.4".into())
        );
        assert_eq!(
            upstream(r#"{"version":"v0.11.0"}"#, island, None),
            Some("0.11.0".into())
        );
    }

    #[test]
    fn the_version_a_build_is_based_on_is_not_news() {
        // Semver sorts 0.10.3 above 0.10.3-island, so this needs the base.
        let island = "0.10.3-island.202612231433";
        assert_eq!(upstream(r#"{"version":"0.10.3"}"#, island, None), None);
        assert_eq!(upstream(r#"{"version":"0.10.2"}"#, island, None), None);
        assert_eq!(upstream(r#"{"version":"0.10.4-rc.1"}"#, island, None), None);
    }

    #[test]
    fn upstream_is_not_news_when_our_build_of_it_is_on_offer() {
        let island = "0.10.3-island.202612231433";
        let manifest = r#"{"version":"0.10.4"}"#;
        assert_eq!(upstream(manifest, island, Some("0.10.4-island.1")), None);
        assert_eq!(
            upstream(manifest, island, Some("0.10.3-island.202612250000")),
            Some("0.10.4".into())
        );
    }

    #[test]
    fn an_unreadable_manifest_is_an_error() {
        for manifest in ["", "Not Found", "{}", r#"{"version":"soon"}"#] {
            assert!(newer_upstream(manifest, &v("0.10.3"), None).is_err());
        }
    }

    #[test]
    fn a_click_is_matched_to_its_update() {
        for update in [
            Update::Build(v("0.10.4-island.202612250000")),
            Update::Upstream(v("0.10.4")),
        ] {
            assert_eq!(Update::from_id(&update.id()), Some(update));
        }
        assert_eq!(Update::from_id("something else"), None);
        assert_eq!(Update::from_id("handy.update.upstream:x&folder=/"), None);
    }

    #[test]
    fn the_claude_link_carries_the_prompt_and_folder() {
        let folder = "/Users/me/my repos/a&b";
        let url = reqwest::Url::parse(&claude_session_url(&v("0.10.4"), folder)).unwrap();
        assert_eq!(
            (url.scheme(), url.host_str(), url.path()),
            ("claude", Some("code"), "/new")
        );
        assert!(!url.query().unwrap().contains('+'));
        let pairs: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(pairs.len(), 2);
        assert_eq!(pairs["folder"], folder);
        assert!(pairs["q"].starts_with("Upstream Handy v0.10.4 is out."));
    }
}
