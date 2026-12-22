//! The highlight layers of a cell (design §8.2): later layers win where they set a color, and
//! attributes add up.

use super::Style;

/// A highlight layer, in the order the layers apply (design §8.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HighlightLayer {
    /// The text (`Normal`) and the `cursorline` background.
    Base,
    /// tree-sitter captures, visible forms of control characters, and `listchars`.
    Syntax,
    /// Diff mode and Git change backgrounds.
    Diff,
    /// Diagnostics underlines.
    Diagnostics,
    /// Matches of the last search with `hlsearch`.
    Search,
    /// The match an incremental search shows.
    IncSearch,
    /// The bracket matching the cursor's.
    MatchParen,
    /// The Visual selection.
    Visual,
}

impl HighlightLayer {
    /// Every layer, in order.
    pub const ALL: [HighlightLayer; 8] = [
        HighlightLayer::Base,
        HighlightLayer::Syntax,
        HighlightLayer::Diff,
        HighlightLayer::Diagnostics,
        HighlightLayer::Search,
        HighlightLayer::IncSearch,
        HighlightLayer::MatchParen,
        HighlightLayer::Visual,
    ];

    const fn index(self) -> usize {
        self as usize
    }
}

/// The styles the layers give one cell.
///
/// # Examples
///
/// ```
/// use vied::core::theme::{Attributes, Color, HighlightLayer, Layers, Style};
///
/// let mut layers = Layers::new(Style::fg(Color::Indexed(7)));
/// // The selection is added last, whatever order the layers are set in.
/// layers.set(HighlightLayer::Visual, Style::PLAIN.with(Attributes::REVERSE));
/// layers.set(HighlightLayer::Syntax, Style::fg(Color::Indexed(2)));
/// let style = layers.resolve();
/// assert_eq!(style.fg, Some(Color::Indexed(2)));
/// assert!(style.attributes.contains(Attributes::REVERSE));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Layers {
    styles: [Option<Style>; HighlightLayer::ALL.len()],
}

impl Layers {
    /// Starts with the base style.
    #[must_use]
    pub fn new(base: Style) -> Self {
        let mut layers = Layers::default();
        layers.set(HighlightLayer::Base, base);
        layers
    }

    /// Sets a layer's style, replacing what the layer had.
    pub fn set(&mut self, layer: HighlightLayer, style: Style) {
        if let Some(slot) = self.styles.get_mut(layer.index()) {
            *slot = Some(style);
        }
    }

    /// Adds `style` on top of what the layer has.
    pub fn add(&mut self, layer: HighlightLayer, style: Style) {
        if let Some(slot) = self.styles.get_mut(layer.index()) {
            *slot = Some(slot.unwrap_or(Style::PLAIN).patch(style));
        }
    }

    /// The cell's style: each layer patched over the ones before it.
    #[must_use]
    pub fn resolve(&self) -> Style {
        self.styles
            .iter()
            .flatten()
            .fold(Style::PLAIN, |style, layer| style.patch(*layer))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::theme::{Attributes, Color};

    #[test]
    fn later_layers_win_where_they_set_a_color() {
        let mut layers = Layers::new(Style {
            fg: Some(Color::Indexed(7)),
            bg: Some(Color::Indexed(0)),
            attributes: Attributes::NONE,
        });
        layers.set(
            HighlightLayer::Base,
            Style {
                fg: Some(Color::Indexed(7)),
                bg: Some(Color::Indexed(8)),
                attributes: Attributes::UNDERLINE,
            },
        );
        layers.set(HighlightLayer::Syntax, Style::fg(Color::Indexed(2)));
        layers.set(
            HighlightLayer::Search,
            Style {
                fg: Some(Color::Indexed(0)),
                bg: Some(Color::Indexed(3)),
                attributes: Attributes::NONE,
            },
        );
        layers.set(
            HighlightLayer::MatchParen,
            Style::PLAIN.with(Attributes::BOLD),
        );
        let style = layers.resolve();
        assert_eq!(style.fg, Some(Color::Indexed(0)));
        assert_eq!(style.bg, Some(Color::Indexed(3)));
        assert!(style.attributes.contains(Attributes::UNDERLINE));
        assert!(style.attributes.contains(Attributes::BOLD));
    }

    #[test]
    fn adding_to_a_layer_patches_it() {
        let mut layers = Layers::default();
        layers.add(HighlightLayer::Syntax, Style::fg(Color::Indexed(1)));
        layers.add(
            HighlightLayer::Syntax,
            Style::PLAIN.with(Attributes::ITALIC),
        );
        let style = layers.resolve();
        assert_eq!(style.fg, Some(Color::Indexed(1)));
        assert!(style.attributes.contains(Attributes::ITALIC));
    }
}
