//! Dual-mode Ratatui + Termina TEA UI for epiCradle (Workspace-first + Raw inline scrollback).

pub mod app;
pub mod effects;
pub mod hitmap;
pub mod mission_views;
pub mod resync;
pub mod runner;
pub mod signals;
pub mod terminal;
pub mod theme;
mod words;

pub use app::{
    Command, ControlPlaneSnapshot, InspectorTab, Message, Model, ModelInit, PaneId, UiMode,
};
pub use effects::TransitionState;
pub use hitmap::{HitMap, RegionId};
pub use resync::{SeqCursor, resync_after};
pub use runner::{
    TuiOptions, map_terminal_event, run_tui, run_tui_with_catalog, run_tui_with_options,
};
pub use terminal::{EpiCradleTerminal, TerminalProtocol};
pub use theme::{Theme, ThemePreset};
