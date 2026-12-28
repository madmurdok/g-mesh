
pub struct S { pub x: u32 }
impl S {
    pub fn get_x(&self) -> u32 { self.x + x() }
}
pub fn x() -> u32 { 0 }

pub struct T;
impl T {
    pub fn y(&self) -> u32 { 1 }
    pub fn call_y(&self) -> u32 { self.y() + T::y(self) }
}
pub fn y() -> u32 { 2 }

pub struct U { pub z: u32 }
impl U {
    pub fn z(&self) -> u32 { self.z }
    pub fn both(&self) -> u32 { self.z + self.z() + U::z(self) }
}

pub fn local() -> u32 { x() + S { x: 1 }.x }
