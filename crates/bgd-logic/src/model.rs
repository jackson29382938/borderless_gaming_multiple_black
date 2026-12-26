//! Plain data the app saves and restores. No Win32 here, so the rules that use
//! it run on any host.

use std::fmt;

use serde::{Deserialize, Serialize};

/// A display resolution in physical pixels.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct Resolution {
    pub width: u32,
    pub height: u32,
}

impl Resolution {
    pub const fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }
}

impl fmt::Display for Resolution {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} × {}", self.width, self.height)
    }
}

/// A resolution together with its refresh rate in hertz.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Mode {
    pub resolution: Resolution,
    pub refresh: u32,
}

impl fmt::Display for Mode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.resolution)?;
        // 0 and 1 mean "hardware default" to the driver, not a real rate.
        if self.refresh > 1 {
            write!(formatter, " @ {} Hz", self.refresh)?;
        }
        Ok(())
    }
}

/// A monitor's rectangle on the virtual desktop, in physical pixels.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Bounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Keeps a dragged area from collapsing to nothing.
pub const MIN_SIZE: u32 = 320;

/// Where the smaller picture sits on the monitor.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub enum Placement {
    /// No emulation: the display driver decides, as with any resolution change.
    #[default]
    Driver,
    Center,
    Top,
    Custom,
}

impl Placement {
    pub const ALL: [Self; 4] = [Self::Driver, Self::Center, Self::Top, Self::Custom];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Driver => "Driver",
            Self::Center => "Centered",
            Self::Top => "Top",
            Self::Custom => "Custom",
        }
    }
}

/// The rectangle a game gets on its monitor, relative to the monitor's top-left.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct ScreenArea {
    pub placement: Placement,
    /// 0 means "not chosen yet": the whole monitor.
    pub width: u32,
    pub height: u32,
    /// Only `Placement::Custom` uses the offset.
    pub x: i32,
    pub y: i32,
}

impl Default for ScreenArea {
    fn default() -> Self {
        Self {
            placement: Placement::Driver,
            width: 0,
            height: 0,
            x: 0,
            y: 0,
        }
    }
}

impl ScreenArea {
    pub fn is_active(&self) -> bool {
        self.placement != Placement::Driver
    }

    /// Switches placement without making the picture jump: a first area starts at
    /// `preferred`, and Custom starts where the preset had put it.
    pub fn select(&mut self, placement: Placement, monitor: Bounds, preferred: (u32, u32)) {
        if self.width == 0 || self.height == 0 {
            (self.width, self.height) = preferred;
        }
        if placement == Placement::Custom && self.placement != Placement::Custom {
            (self.x, self.y) = self.offset_on(monitor);
        }
        self.placement = placement;
    }

    /// The size on this monitor, never larger than it.
    pub fn size_on(&self, monitor: Bounds) -> (u32, u32) {
        let fit = |size: u32, limit: u32| match size {
            0 => limit,
            size => size.max(MIN_SIZE).min(limit),
        };
        (
            fit(self.width, monitor.width),
            fit(self.height, monitor.height),
        )
    }

    /// The offset inside the monitor that this placement resolves to.
    pub fn offset_on(&self, monitor: Bounds) -> (i32, i32) {
        let (width, height) = self.size_on(monitor);
        let free_x = i32::try_from(monitor.width - width).unwrap_or(i32::MAX);
        let free_y = i32::try_from(monitor.height - height).unwrap_or(i32::MAX);
        match self.placement {
            Placement::Custom => (self.x.clamp(0, free_x), self.y.clamp(0, free_y)),
            Placement::Top => (free_x / 2, 0),
            Placement::Driver | Placement::Center => (free_x / 2, free_y / 2),
        }
    }

    /// The area in virtual-desktop coordinates.
    pub fn bounds(&self, monitor: Bounds) -> Bounds {
        let (width, height) = self.size_on(monitor);
        let (x, y) = self.offset_on(monitor);
        Bounds {
            x: monitor.x.saturating_add(x),
            y: monitor.y.saturating_add(y),
            width,
            height,
        }
    }
}

/// The default audio endpoints for each Windows role, by device id.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct OutputSnapshot {
    pub console: String,
    pub multimedia: String,
    pub communications: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    const MONITOR: Bounds = Bounds {
        x: 1920,
        y: 0,
        width: 1920,
        height: 1080,
    };

    fn area(placement: Placement, width: u32, height: u32) -> ScreenArea {
        ScreenArea {
            placement,
            width,
            height,
            x: 40,
            y: 5_000,
        }
    }

    #[test]
    fn presets_center_horizontally_and_pin_the_top_or_the_middle() {
        let top = area(Placement::Top, 1600, 900).bounds(MONITOR);
        assert_eq!((top.x, top.y), (1920 + 160, 0));
        let center = area(Placement::Center, 1600, 900).bounds(MONITOR);
        assert_eq!((center.x, center.y), (1920 + 160, 90));
    }

    #[test]
    fn custom_offsets_and_sizes_are_kept_inside_the_monitor() {
        let custom = area(Placement::Custom, 1600, 900).bounds(MONITOR);
        assert_eq!((custom.x, custom.y), (1920 + 40, 180));
        let huge = area(Placement::Custom, 9_999, 10).bounds(MONITOR);
        assert_eq!((huge.width, huge.height), (1920, MIN_SIZE));
        assert_eq!(area(Placement::Center, 0, 0).bounds(MONITOR), MONITOR);
    }

    #[test]
    fn a_negative_custom_offset_is_pulled_back_onto_the_monitor() {
        let mut shown = area(Placement::Custom, 800, 600);
        shown.x = -500;
        shown.y = -1;
        assert_eq!(shown.bounds(MONITOR).x, MONITOR.x);
        assert_eq!(shown.bounds(MONITOR).y, 0);
    }

    #[test]
    fn a_monitor_smaller_than_the_minimum_size_is_filled_not_overflowed() {
        let tiny = Bounds {
            x: 0,
            y: 0,
            width: 200,
            height: 100,
        };
        let shown = area(Placement::Center, 1600, 900).bounds(tiny);
        assert_eq!(shown, tiny);
    }

    #[test]
    fn choosing_custom_keeps_the_preset_position() {
        let mut shown = ScreenArea::default();
        shown.select(Placement::Top, MONITOR, (1600, 900));
        assert_eq!(
            shown.bounds(MONITOR),
            area(Placement::Top, 1600, 900).bounds(MONITOR)
        );
        shown.select(Placement::Custom, MONITOR, (800, 600));
        assert_eq!((shown.width, shown.x, shown.y), (1600, 160, 0));
    }

    #[test]
    fn a_saved_area_missing_fields_reads_as_the_whole_monitor() {
        let shown: ScreenArea = ron::from_str("(placement:Top)").unwrap();
        assert_eq!((shown.width, shown.height), (0, 0));
        assert_eq!(shown.bounds(MONITOR), MONITOR);
    }

    #[test]
    fn modes_print_the_refresh_only_when_it_is_real() {
        let mode = |refresh| Mode {
            resolution: Resolution::new(3440, 1440),
            refresh,
        };
        assert_eq!(mode(1).to_string(), "3440 × 1440");
        assert_eq!(mode(144).to_string(), "3440 × 1440 @ 144 Hz");
    }
}
