
use crate::m::{x, y, S, T, U};
use crate::m;

pub fn use_free() -> u32 { x() + y() + m::x() + m::y() }
pub fn via_prelude() -> u32 { crate::prelude::y() }
pub fn use_members(t: &T, u: &U) -> u32 { T::y(t) + U::z(u) + m::T::y(t) }
pub fn use_field(s: &S) -> u32 { s.x }
