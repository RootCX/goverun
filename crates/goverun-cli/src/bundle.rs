//! Generated once by build.rs for both the CLI and release tooling.
pub const IMAGES: &str = include_str!(concat!(env!("OUT_DIR"), "/images.json"));
pub const CHARTS: [(&str, &[u8]); 3] = [
    (
        "goverun",
        include_bytes!(concat!(env!("OUT_DIR"), "/goverun.tgz")),
    ),
    (
        "goverun-database",
        include_bytes!(concat!(env!("OUT_DIR"), "/goverun-database.tgz")),
    ),
    (
        "goverun-workload",
        include_bytes!(concat!(env!("OUT_DIR"), "/goverun-workload.tgz")),
    ),
];
