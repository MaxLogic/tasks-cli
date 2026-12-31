#[cfg(feature = "server")]
pub mod cli;
#[cfg(feature = "server")]
pub mod hosted;
#[cfg(feature = "server")]
pub mod https;
#[cfg(feature = "server")]
pub mod pg;
#[allow(dead_code)]
pub mod process;
#[cfg(feature = "server")]
pub mod remote_fixture;
pub mod temp;

#[cfg(feature = "server")]
#[allow(dead_code)]
pub struct Database {
    pub schema: pg::Schema,
    _root: temp::TempDir,
}

#[cfg(feature = "server")]
#[allow(dead_code)]
impl Database {
    pub fn new() -> Self {
        let root = temp::TempDir::new();
        Self {
            schema: pg::Schema::new(root.path()),
            _root: root,
        }
    }
}
