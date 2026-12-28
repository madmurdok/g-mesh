pub mod storage {
    pub mod schema {
        pub use super::state::*;
    }
    pub mod state {
        pub fn record_failure() {}
    }
}
