//! agentboot's shared code, used by the `agentboot` CLI and the stick's `ab-live` tools.

pub mod image;
pub mod iso9660;
pub mod slot;
pub mod theme;

/// Boot screen layout shared by the GRUB theme and the Plymouth splash, in
/// pixels from the screen's vertical centre, so the avatar does not move when
/// GRUB hands over to the splash.
pub mod layout {
    pub const AVATAR: u32 = 176;
    pub const AVATAR_TOP: i32 = -188;
    pub const WORDMARK_TOP: i32 = 16;
    pub const WORDMARK_HEIGHT: u32 = 36;
    pub const MENU_TOP: i32 = 96;
    pub const MENU_WIDTH: u32 = 300;
    pub const COMET_TOP: i32 = 60; // 72 below the avatar
    pub const COMET_CELLS: usize = 22;
    pub const CAPTION_FROM_BOTTOM: u32 = 60;
    pub const CAPTION_WIDTH: u32 = 190;
    pub const CAPTION_HEIGHT: u32 = 30;
}
