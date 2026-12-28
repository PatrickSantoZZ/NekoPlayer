//! Which app Android shows in front, and its name as the launcher shows it
//! (for the Discord status). Android itself gives app names to shell only
//! through the launcher's own dump, which lists every app with its title.

use std::collections::HashMap;
use std::io;

use super::adbd::AdbdLink;

const LAUNCHER: &str = "com.google.android.apps.nexuslauncher";
/// The app names NekoLauncher writes (package and name, tab-separated).
const NAMES_FILE: &str = "/sdcard/Android/data/com.nekoplayer.launcher/files/app-names.txt";

/// What is in front.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Foreground {
    /// The home screen.
    Home,
    /// An app: its package and, if the launcher knows it, its name.
    App { package: String, name: Option<String> },
}

/// Looks up the app in front; app names are remembered, so the launcher's
/// (large) dump is read only for apps not seen before.
pub struct ForegroundWatcher {
    link: AdbdLink,
    names: HashMap<String, String>,
}

impl ForegroundWatcher {
    /// A watcher on `link` (developer tools; the player uses `Vm::foreground_watcher`).
    pub fn for_link(link: AdbdLink) -> Self {
        Self::new(link)
    }

    pub(super) fn new(link: AdbdLink) -> Self {
        Self { link, names: HashMap::new() }
    }

    pub fn check(&mut self) -> io::Result<Option<Foreground>> {
        let top = self.link.with(|a| a.shell("dumpsys activity activities | grep -m1 topResumedActivity"))?;
        let Some(package) = top_package(&top) else { return Ok(None) };
        // Either home screen: NekoLauncher (the default) or Google's.
        if package == LAUNCHER || package == crate::launcher::PACKAGE {
            return Ok(Some(Foreground::Home));
        }
        if !self.names.contains_key(&package) {
            let listed = self.link.with(|a| a.shell(&format!("cat {NAMES_FILE} 2>/dev/null")))?;
            self.names.extend(listed_names(&listed));
        }
        if !self.names.contains_key(&package) {
            let dump = self.link.with(|a| {
                a.shell(&format!("dumpsys activity {LAUNCHER}/.NexusLauncherActivity | grep 'title='"))
            })?;
            self.names.extend(app_names(&dump));
        }
        let name = self.names.get(&package).cloned();
        Ok(Some(Foreground::App { package, name }))
    }
}

/// The package of `topResumedActivity=ActivityRecord{… u0 <package>/<activity> t9}`.
fn top_package(text: &str) -> Option<String> {
    let line = text.lines().find(|l| l.contains("topResumedActivity"))?;
    let component = line.split_whitespace().find(|w| w.contains('/'))?;
    Some(component.split('/').next()?.to_owned()).filter(|p| !p.is_empty())
}

/// Package → name from NekoLauncher's list ("<package>\t<name>" per line).
fn listed_names(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|l| l.split_once('\t'))
        .filter(|(p, n)| !p.is_empty() && !n.trim().is_empty())
        .map(|(p, n)| (p.to_owned(), n.trim().to_owned()))
        .collect()
}

/// Package → title from the launcher's item list ("… ComponentInfo{<package>/…}
/// … title=<name> supportsMultiInstance=…").
fn app_names(dump: &str) -> HashMap<String, String> {
    let mut names = HashMap::new();
    for line in dump.lines() {
        // Placeholders (an app still downloading, or a download given up) have no
        // activity: "ComponentInfo{<package>/}". Only real app entries count.
        let Some((package, activity)) =
            line.split("ComponentInfo{").nth(1).and_then(|r| r.split('}').next()).and_then(|c| c.split_once('/'))
        else {
            continue;
        };
        if activity.is_empty() {
            continue;
        }
        let Some(title) = line.split("title=").nth(1).and_then(|r| r.split(" supportsMultiInstance").next()) else {
            continue;
        };
        let title = title.trim();
        if !title.is_empty() && title != "null" && !line.contains("marked broken") {
            names.entry(package.to_owned()).or_insert_with(|| title.to_owned());
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_app_in_front() {
        let line = "    topResumedActivity=ActivityRecord{185706203 u0 com.YoStarEN.AzurLane/com.manjuu.azurlane.MainActivity t13}";
        assert_eq!(top_package(line).as_deref(), Some("com.YoStarEN.AzurLane"));
        assert_eq!(top_package("nothing"), None);
    }

    #[test]
    fn reads_neko_launchers_names() {
        let names = listed_names("com.YoStarEN.AzurLane\tAzur Lane\ncom.android.chrome\tChrome\nbroken line\n\tx\n");
        assert_eq!(names.get("com.YoStarEN.AzurLane").map(String::as_str), Some("Azur Lane"));
        assert_eq!(names.len(), 2);
    }

    #[test]
    fn reads_app_names_from_the_launcher() {
        let dump = "12.12.26 21:19 AddWorkspaceItemsTask Adding item info to workspace: ItemInfo(id=-1 type=APP targetComponent=ComponentInfo{com.YoStarEN.AzurLane/} screen=1 title=Wird heruntergeladen supportsMultiInstance=false nonResizeable=false)\n\
            \t\tItemInfo(id=-1 type=APP targetComponent=ComponentInfo{com.YoStarEN.AzurLane/com.manjuu.azurlane.PrePermissionActivity} screen=0 title=Azur Lane supportsMultiInstance=false nonResizeable=false)\n\
            \t\tItemInfo(id=3 targetComponent=ComponentInfo{com.android.chrome/com.google.android.apps.chrome.Main} title=Chrome supportsMultiInstance=true nonResizeable=false)\n\
            \t\tItemInfo(id=-1 targetComponent=ComponentInfo{com.example.game/} title=Wird heruntergeladen supportsMultiInstance=false) marked broken with install info\n\
            \t\tItemInfo(id=9 title=null)\n";
        let names = app_names(dump);
        assert_eq!(names.get("com.YoStarEN.AzurLane").map(String::as_str), Some("Azur Lane"));
        assert_eq!(names.get("com.android.chrome").map(String::as_str), Some("Chrome"));
        assert!(!names.contains_key("com.example.game"), "items still installing are left out");
        assert_eq!(names.len(), 2);
    }
}
