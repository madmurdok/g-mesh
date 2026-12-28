#![allow(non_snake_case)]

pub enum E {
    U,
    T(u8),
    S { a: u8 },
}

pub fn T() {}

pub fn local() -> E {
    E::T(0)
}

pub enum C {
    #[cfg(feature = "x")]
    X(u8),
    #[cfg(not(feature = "x"))]
    X,
}
