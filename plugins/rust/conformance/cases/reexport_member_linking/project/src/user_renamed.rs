use crate::named::Renamed;

pub fn run() -> u32 {
    let t = Renamed { f: 1 };
    Renamed::m(&t)
}
