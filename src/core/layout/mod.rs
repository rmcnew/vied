//! Windows, the split tree of a tab page, and tab pages (design §8.1, `:help windows`,
//! `:help tab-page`).

mod frame;
mod window;

pub use frame::{
    ClosePreference, Direction, Layout, LayoutError, MAX_EXTENT, Removed, SizeOptions,
    SplitRequest, StatusLines, WindowArea, WindowId,
};
pub use window::{DiffSaved, Window};
