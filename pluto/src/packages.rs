use serde::{Deserialize, Serialize};

pub const INSTALL_TOOL: &str = "install_vm_package";

pub fn valid_package_name(name: &str) -> bool {
    name.len() <= 255
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && !name.ends_with(".apk")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._+-".contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_names_reject_paths_and_apk_expressions() {
        for name in ["tree", "python3-dev", "lua5.4", "libstdc++"] {
            assert!(valid_package_name(name), "{name}");
        }
        for name in [
            "",
            "-q",
            "./tree",
            "tree.apk",
            "tree=1",
            "tree@testing",
            "cmd:tree",
            "tree;id",
            "tree\n",
            " tree",
            "tree*",
            "trée",
        ] {
            assert!(!valid_package_name(name), "{name:?}");
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "status", content = "message", rename_all = "snake_case")]
pub enum PackageOutcome {
    Installed,
    AlreadyInstalled,
    Skipped,
    Failed(String),
}

impl PackageOutcome {
    pub fn message(&self, package: &str) -> String {
        match self {
            Self::Installed => format!("Installed {package}."),
            Self::AlreadyInstalled => format!("{package} is already installed."),
            Self::Skipped => format!("Skipped {package} for this chat. Do not request it again."),
            Self::Failed(error) => {
                format!("Could not install {package}: {error}. Do not retry in this turn.")
            }
        }
    }
}
