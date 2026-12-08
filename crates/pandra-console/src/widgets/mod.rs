//! The widgets the console's screens share. Each draws in the area it is given and never reads
//! the frame's size, so a later frontend can draw them in a part of the terminal.

pub(crate) mod question;
pub(crate) mod rows;
pub(crate) mod typed;
pub(crate) mod viewport;
