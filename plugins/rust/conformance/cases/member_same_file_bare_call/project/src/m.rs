
pub struct T;
impl T {
    pub fn y(&self) -> u32 { 1 }
    pub fn call_y(&self) -> u32 { y() + T::y(self) }
}
pub trait Tr {
    fn y() -> u32;
}
impl Tr for T {
    fn y() -> u32 { 3 }
}
pub fn y() -> u32 { 2 }
pub fn local() -> u32 { y() + <T as Tr>::y() }
