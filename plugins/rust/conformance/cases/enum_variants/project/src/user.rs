use crate::m::E;

pub fn make() -> E {
    E::T(1)
}

pub fn unit() -> E {
    E::U
}

pub fn record() -> E {
    E::S { a: 2 }
}
