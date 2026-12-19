//! Icons and the logo, compiled into the binary and served to GPUI's `svg()`
//! and `img()` elements.

use std::borrow::Cow;

use gpui::{AssetSource, SharedString};

pub struct Assets;

/// An icon in `src/icons`. GPUI paints it in the element's text color.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Back,
    Check,
    Home,
    Logout,
    Play,
    Restart,
    Search,
    Star,
}

/// The JellyPi raspberry without its tile (`logo/jellypi-mark-256.png` at the
/// repo root), for `img()`. 211x256.
pub const LOGO: &str = "logo.png";

impl Icon {
    pub fn path(self) -> &'static str {
        match self {
            Self::Back => "icons/back.svg",
            Self::Check => "icons/check.svg",
            Self::Home => "icons/home.svg",
            Self::Logout => "icons/logout.svg",
            Self::Play => "icons/play.svg",
            Self::Restart => "icons/restart.svg",
            Self::Search => "icons/search.svg",
            Self::Star => "icons/star.svg",
        }
    }
}

const ICONS: &[(&str, &[u8])] = &[
    ("icons/back.svg", include_bytes!("icons/back.svg")),
    ("icons/check.svg", include_bytes!("icons/check.svg")),
    ("icons/home.svg", include_bytes!("icons/home.svg")),
    ("icons/logout.svg", include_bytes!("icons/logout.svg")),
    ("icons/play.svg", include_bytes!("icons/play.svg")),
    ("icons/restart.svg", include_bytes!("icons/restart.svg")),
    ("icons/search.svg", include_bytes!("icons/search.svg")),
    ("icons/star.svg", include_bytes!("icons/star.svg")),
    (LOGO, include_bytes!("logo.png")),
];

impl AssetSource for Assets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        Ok(ICONS
            .iter()
            .find(|(name, _)| *name == path)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        Ok(ICONS
            .iter()
            .filter(|(name, _)| name.starts_with(path))
            .map(|(name, _)| (*name).into())
            .collect())
    }
}
