use crate::prelude::*;

pub struct Megaphone;

impl Loud for Megaphone {
    fn speak(&self) -> u8 {
        1
    }
}
