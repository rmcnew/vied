//! Windows, the split tree of a tab page, and tab pages (design §8.1, `:help windows`,
//! `:help tab-page`).

mod frame;
mod window;

pub use frame::{
    ClosePreference, Direction, Layout, LayoutError, Removed, SplitRequest, StatusLines,
    WindowArea, WindowId,
};
pub use window::Window;
