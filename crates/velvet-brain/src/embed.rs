pub(crate) struct EmbeddedAsset {
    pub raw: &'static [u8],
    pub gzip: Option<&'static [u8]>,
}

include!(concat!(env!("OUT_DIR"), "/remote_assets.rs"));
