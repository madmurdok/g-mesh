use crate::named::T;

pub fn run() -> u32 {
    let t = T { f: 1 };
    T::m(&t)
}
