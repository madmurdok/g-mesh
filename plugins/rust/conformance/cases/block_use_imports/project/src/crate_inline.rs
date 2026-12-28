pub fn go() -> String {
    serde_json::to_string(&1).unwrap()
}
