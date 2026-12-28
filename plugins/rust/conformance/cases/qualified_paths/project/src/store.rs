
pub trait Show { fn show(&self) -> u8; }
pub struct Holder<T> { pub inner: T }
impl<T> Holder<T> {
    pub fn inner(&self) -> u8 { 0 }
}
impl<'a, T> Show for &'a Holder<T> {
    fn show(&self) -> u8 { 1 }
}
