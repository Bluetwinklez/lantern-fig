// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! A JPEG header check run before any JPEG from a file is decoded: on the canvas and in exports
//! (`lantern-fig-render`) and for the pictures files carry ([`crate::thumbnail`]).

pub use lantern_jpeg::finer_than_first;
