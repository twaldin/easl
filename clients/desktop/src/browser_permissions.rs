use super::{Fault, Lease, lock};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{collections::BTreeMap, fs, io, path::Path, sync::Mutex};

const FILE: &str = "easl-permissions.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Permission {
    Camera,
    Microphone,
    Geolocation,
}

impl Permission {
    fn name(self) -> &'static str {
        match self {
            Self::Camera => "camera",
            Self::Microphone => "microphone",
            Self::Geolocation => "geolocation",
        }
    }

    pub(super) fn label(kinds: &[Self]) -> Option<&'static str> {
        Some(match kinds {
            [Self::Camera] => "Camera",
            [Self::Microphone] => "Microphone",
            [Self::Geolocation] => "Location",
            [Self::Camera, Self::Microphone] => "Camera and microphone",
            _ => return None,
        })
    }
}

type Choices = BTreeMap<String, BTreeMap<Permission, bool>>;

#[derive(Default)]
pub(super) struct Permits(Mutex<Choices>);

impl Permits {
    pub(super) async fn load(&self, dir: &Path, browser: &Lease) {
        let path = dir.join(FILE);
        let choices: Choices = smol::unblock(move || fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()).await;
        for (origin, kinds) in &choices {
            for (&kind, &allow) in kinds {
                if allow {
                    browser.post("Browser.setPermission", setting(origin, kind, true));
                }
            }
        }
        *lock(&self.0) = choices;
    }

    pub(super) fn undecided(&self, origin: &str, mut wants: Vec<Permission>) -> Vec<Permission> {
        let choices = lock(&self.0);
        if let Some(known) = choices.get(origin) {
            if wants.iter().any(|kind| known.get(kind) == Some(&false)) {
                return Vec::new();
            }
            wants.retain(|kind| !known.contains_key(kind));
        }
        wants.sort_unstable();
        wants.dedup();
        wants
    }

    /// The caller serializes these with profile launch and clearing, so the file agrees with Chrome.
    pub(super) async fn remember(&self, dir: &Path, browser: &Lease, origin: &str, kinds: Vec<Permission>, allow: bool) -> Result<(), Fault> {
        let kinds = self.undecided(origin, kinds);
        if kinds.is_empty() {
            return Ok(());
        }
        for &kind in &kinds {
            browser.call("Browser.setPermission", setting(origin, kind, allow)).await?;
        }
        let bytes = {
            let mut choices = lock(&self.0);
            choices.entry(origin.to_owned()).or_default().extend(kinds.into_iter().map(|kind| (kind, allow)));
            serde_json::to_vec(&*choices).map_err(|err| Fault::Refused(err.to_string()))?
        };
        let dir = dir.to_owned();
        smol::unblock(move || save(&dir, &bytes)).await.map_err(|err| Fault::Refused(err.to_string()))
    }
}

fn save(dir: &Path, bytes: &[u8]) -> io::Result<()> {
    let temp = dir.join("easl-permissions.json.new");
    fs::write(&temp, bytes)?;
    fs::rename(temp, dir.join(FILE))
}

fn setting(origin: &str, kind: Permission, allow: bool) -> serde_json::Value {
    json!({"origin": origin, "permission": {"name": kind.name()}, "setting": if allow { "granted" } else { "denied" }})
}

#[cfg(test)]
mod tests {
    use super::*;
    use Permission::*;

    #[test]
    fn a_site_grant_does_not_cover_another_origin_or_unasked_devices() {
        let made: Choices = serde_json::from_value(json!({"https://site.test": {"camera": true, "geolocation": false}})).unwrap();
        let permits = Permits(Mutex::new(made));
        assert_eq!(permits.undecided("https://site.test", vec![Camera, Microphone]), vec![Microphone]);
        assert!(permits.undecided("https://site.test", vec![Geolocation]).is_empty());
        assert_eq!(permits.undecided("https://site.test:8443", vec![Camera]), vec![Camera]);
        assert_eq!(permits.undecided("https://other.test", vec![Geolocation]), vec![Geolocation]);
    }
}
