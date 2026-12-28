pub fn go() {
    let f = || {
        use crate::cli::clean::run;
        run();
    };
    f();
}
