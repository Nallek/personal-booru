use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

fn default_zero() -> u32 {
    0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub results: String,
    pub tags: String,
    pub nav: String,
    pub size: String,
    pub grid_layout: String,
    #[serde(rename = "navCollapsed")]
    pub nav_collapsed: bool,
    #[serde(rename = "navAuto")]
    pub nav_auto: bool,
    pub muted: bool,
    pub auto: bool,
    pub curve: bool,
    pub autoplay: bool,
    pub vol: f32,
    pub browse_auto: bool,
    pub browse_tab: i64,
    pub feeds_network: bool,
    pub tag_on_add: bool,
    pub tag_quiet_sec: u32,
    pub auto_tag_on_unlock: bool,
    pub panic_hotkey: String,
    pub panic_action: String,
    pub decoy_theme: String,
    pub hotkeys: BTreeMap<String, Vec<String>>,
    pub hotkey_tap_ms: u32,
    pub hotkey_hold_ms: u32,
    pub update_url: String,
    pub update_channel: String,
    pub auto_check_updates: bool,
    pub nsfw_blur: bool,
    pub nsfw_blur_px: u32,
    pub nsfw_blur_scope: String,
    pub nsfw_blur_sensitive: bool,
    pub nsfw_blur_hover_reveal: bool,
    pub nsfw_reblur_idle_sec: u32,
    #[serde(default = "default_zero")]
    pub nsfw_blur_ver: u32,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            results: "pages".into(),
            tags: "left".into(),
            nav: "left".into(),
            size: "M".into(),
            grid_layout: "square".into(),
            nav_collapsed: false,
            nav_auto: false,
            muted: false,
            auto: true,
            curve: false,
            autoplay: false,
            vol: 0.8,
            browse_auto: false,
            browse_tab: 0,
            feeds_network: false,
            tag_on_add: true,
            tag_quiet_sec: 120,
            auto_tag_on_unlock: true,
            panic_hotkey: "2x Escape".into(),
            panic_action: "lock_close".into(),
            decoy_theme: String::new(),
            hotkeys: BTreeMap::new(),
            hotkey_tap_ms: 400,
            hotkey_hold_ms: 450,
            update_url: crate::updater::DEFAULT_GITHUB_UPDATE_URL.into(),
            update_channel: "stable".into(),
            auto_check_updates: false,
            nsfw_blur: true,
            nsfw_blur_px: 28,
            nsfw_blur_scope: "all".into(),
            nsfw_blur_sensitive: false,
            nsfw_blur_hover_reveal: false,
            nsfw_reblur_idle_sec: 0,
            nsfw_blur_ver: 2,
        }
    }
}

impl Prefs {
    pub fn validate(&mut self) {
        if !matches!(self.results.as_str(), "pages" | "scroll" | "fit") {
            self.results = "pages".into();
        }
        if !matches!(self.tags.as_str(), "left" | "right" | "hidden") {
            self.tags = "left".into();
        }
        if !matches!(self.nav.as_str(), "left" | "right") {
            self.nav = "left".into();
        }
        if !matches!(self.size.as_str(), "S" | "M" | "L" | "XL") {
            self.size = "M".into();
        }
        if !matches!(self.grid_layout.as_str(), "square" | "packed" | "orig") {
            self.grid_layout = "square".into();
        }
        if !self.vol.is_finite() {
            self.vol = 0.8;
        }
        self.vol = self.vol.clamp(0.0, 1.0);
        self.tag_quiet_sec = self.tag_quiet_sec.clamp(5, 3600);
        if !matches!(self.panic_action.as_str(), "lock_close" | "switch_decoy") {
            self.panic_action = "lock_close".into();
        }
        if self.panic_hotkey.len() > 64 {
            self.panic_hotkey = "2x Escape".into();
        }
        self.hotkey_tap_ms = self.hotkey_tap_ms.clamp(150, 1000);
        self.hotkey_hold_ms = self.hotkey_hold_ms.clamp(200, 2000);
        // Sanitize custom hotkey bindings map (keep <= 40 actions, <= 5 bindings each, <= 64 chars)
        let mut clean_hk = BTreeMap::new();
        for (k, list) in std::mem::take(&mut self.hotkeys).into_iter().take(40) {
            if k.is_empty() || k.len() > 32 {
                continue;
            }
            let cleaned_list: Vec<String> = list
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty() && s.len() <= 64)
                .take(5)
                .collect();
            clean_hk.insert(k, cleaned_list);
        }
        self.hotkeys = clean_hk;
        if !self.decoy_theme.is_empty()
            && !matches!(
                self.decoy_theme.as_str(),
                "cats" | "nature" | "sfw-assorted" | "sfw-anime"
            )
        {
            self.decoy_theme.clear();
        }
        self.update_url = self.update_url.trim().to_string();
        if self.update_url.len() > 2048 || self.update_url.chars().any(|c| c.is_control()) {
            self.update_url.clear();
        }
        if !matches!(self.update_channel.as_str(), "stable" | "beta") {
            self.update_channel = "stable".into();
        }
        if !matches!(self.nsfw_blur_scope.as_str(), "all" | "nsfw") {
            self.nsfw_blur_scope = "all".into();
        }
        self.nsfw_blur_px = self.nsfw_blur_px.clamp(2, 48);
        self.nsfw_reblur_idle_sec = self.nsfw_reblur_idle_sec.min(3600);
    }

    pub fn load_from_mount(mount_path: &Path) -> Self {
        let p = mount_path.join(".lockedbooru").join("prefs.json");
        let Ok(raw) = std::fs::read_to_string(&p) else {
            return Self::default();
        };
        let mut prefs = serde_json::from_str::<Self>(&raw).unwrap_or_default();
        let migrated = if prefs.nsfw_blur_ver < 1 {
            prefs.nsfw_blur = true;
            prefs.nsfw_blur_px = 28;
            prefs.nsfw_blur_scope = "all".into();
            prefs.nsfw_blur_ver = 2;
            true
        } else if prefs.nsfw_blur_ver < 2 {
            prefs.nsfw_blur_scope = "all".into();
            prefs.nsfw_blur_ver = 2;
            true
        } else {
            false
        };
        prefs.validate();
        if migrated {
            let _ = prefs.save_to_mount(mount_path);
        }
        prefs
    }

    pub fn save_to_mount(&mut self, mount_path: &Path) -> std::io::Result<()> {
        if self.nsfw_blur_ver < 2 {
            self.nsfw_blur_ver = 2;
        }
        self.validate();
        let dir = mount_path.join(".lockedbooru");
        std::fs::create_dir_all(&dir)?;
        let dst = dir.join("prefs.json");
        let tmp = dir.join("prefs.json.tmp");
        let body = serde_json::to_vec_pretty(self).unwrap_or_else(|_| b"{}".to_vec());
        std::fs::write(&tmp, body)?;
        let _ = std::fs::rename(&tmp, &dst).or_else(|_| {
            std::fs::copy(&tmp, &dst)?;
            std::fs::remove_file(&tmp)
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_to_heavy_nsfw_blur_and_migrates_existing_vaults_once() {
        let def = Prefs::default();
        assert!(def.nsfw_blur);
        assert_eq!(def.nsfw_blur_px, 28);
        assert_eq!(def.nsfw_blur_scope, "all");
        assert_eq!(def.nsfw_blur_ver, 2);

        let dir = std::env::temp_dir().join(format!(
            "lb_prefs_blur_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let meta = dir.join(".lockedbooru");
        std::fs::create_dir_all(&meta).unwrap();

        // Simulate existing vault written before heavy-blur default (e.g. v0.6.3 with blur off)
        std::fs::write(
            meta.join("prefs.json"),
            r#"{"size":"L","nsfw_blur":false,"nsfw_blur_px":14}"#,
        )
        .unwrap();

        let mut loaded = Prefs::load_from_mount(&dir);
        assert_eq!(loaded.size, "L");
        assert!(loaded.nsfw_blur);
        assert_eq!(loaded.nsfw_blur_px, 28);
        assert_eq!(loaded.nsfw_blur_scope, "all");
        assert_eq!(loaded.nsfw_blur_ver, 2);

        // User explicitly disables blur or changes scope after migration — must stick on next load
        loaded.nsfw_blur = false;
        loaded.nsfw_blur_px = 10;
        loaded.nsfw_blur_scope = "nsfw".into();
        loaded.save_to_mount(&dir).unwrap();

        let reloaded = Prefs::load_from_mount(&dir);
        assert!(!reloaded.nsfw_blur);
        assert_eq!(reloaded.nsfw_blur_px, 10);
        assert_eq!(reloaded.nsfw_blur_scope, "nsfw");
        assert_eq!(reloaded.nsfw_blur_ver, 2);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
