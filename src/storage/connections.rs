use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

use crate::app::state::ConnectionProfile;
use crate::error::{AppError, AppResult};

fn connections_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("kafka-tui")
}

fn private_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    options.mode(0o600);
    options
}

fn edit_profiles<T>(
    dir: &Path,
    edit: impl FnOnce(&mut Vec<ConnectionProfile>) -> (T, bool),
) -> AppResult<T> {
    let run = || -> anyhow::Result<T> {
        fs::create_dir_all(dir)?;
        let lock = private_options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join("connections.lock"))?;
        lock.lock()?;

        let path = dir.join("connections.json");
        let mut profiles: Vec<ConnectionProfile> = match File::open(&path) {
            Ok(mut file) => {
                #[cfg(unix)]
                if file.metadata()?.permissions().mode() & 0o777 != 0o600 {
                    file.set_permissions(fs::Permissions::from_mode(0o600))?;
                }
                let mut content = String::new();
                file.read_to_string(&mut content)?;
                if content.trim().is_empty() {
                    Vec::new()
                } else {
                    serde_json::from_str(&content)?
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error.into()),
        };
        let (result, mut changed) = edit(&mut profiles);
        for profile in &mut profiles {
            if let Some(secret) = profile
                .auth
                .password_mut()
                .filter(|value| !value.is_empty())
            {
                secret.clear();
                changed = true;
            }
        }
        if changed {
            write_profiles(&path, &profiles)?;
        }
        Ok(result)
    };
    run().map_err(|error| AppError::Config(format!("Connection profiles: {error}")))
}

fn write_profiles(path: &Path, profiles: &[ConnectionProfile]) -> anyhow::Result<()> {
    let temp = path.with_file_name(format!("connections.{}.tmp", uuid::Uuid::new_v4()));
    let mut file = private_options().write(true).create_new(true).open(&temp)?;
    let result = (|| -> anyhow::Result<()> {
        serde_json::to_writer_pretty(&mut file, profiles)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)?;
        #[cfg(unix)]
        File::open(path.parent().expect("profile file has a parent"))?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

pub fn load_connections() -> AppResult<Vec<ConnectionProfile>> {
    let dir = connections_dir();
    edit_profiles(&dir, |profiles| {
        let mut result = profiles.clone();
        for profile in &mut result {
            if let Some(secret) = profile.auth.password_mut() {
                secret.clear();
            }
        }
        (result, false)
    })
}

pub fn save_connection(profile: &ConnectionProfile) -> AppResult<()> {
    edit_profiles(&connections_dir(), |profiles| {
        if let Some(existing) = profiles.iter_mut().find(|p| p.id == profile.id) {
            *existing = profile.clone();
        } else {
            profiles.push(profile.clone());
        }
        ((), true)
    })
}

pub fn delete_connection(id: uuid::Uuid) -> AppResult<()> {
    edit_profiles(&connections_dir(), |profiles| {
        let original_count = profiles.len();
        profiles.retain(|p| p.id != id);
        ((), profiles.len() != original_count)
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::app::state::AuthConfig;

    #[test]
    fn writes_private_profiles_without_passwords_and_preserves_other_updates() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let profile = ConnectionProfile {
            auth: AuthConfig::SaslPlain {
                username: "example".into(),
                password: "synthetic-secret".into(),
            },
            ..Default::default()
        };
        fs::create_dir(&dir).unwrap();
        let path = dir.join("connections.json");
        fs::write(&path, serde_json::to_vec(&[profile]).unwrap()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();

        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    edit_profiles(&dir, |profiles| {
                        profiles.push(ConnectionProfile::default());
                        ((), true)
                    })
                    .unwrap();
                });
            }
        });

        let content = fs::read_to_string(&path).unwrap();
        assert!(!content.contains("synthetic-secret"));
        assert_eq!(
            serde_json::from_str::<Vec<ConnectionProfile>>(&content)
                .unwrap()
                .len(),
            5
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
