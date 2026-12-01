//! Wasmtime Component Model bindings for both provider ABIs:
//! `wit/velvet-provider.wit` (`velvet:provider@0.1.0`) and
//! `wit/velvet-provider-v2.wit` (`velvet:provider@0.2.0`).
//!
//! Each `bindgen!` names its WIT *file*: one directory can only hold one
//! package. Within a version, every world imports the same `http` + `types`
//! interfaces, so the later worlds reuse the first world's generated types via
//! `with`, which lets one `Host` impl per version serve every plugin. The two
//! versions are distinct instance names in the linker
//! (`velvet:provider/http@0.1.0` vs `@0.2.0`), so both hosts coexist.

pub mod catalog {
    wasmtime::component::bindgen!({
        world: "catalog-plugin",
        path: "../../wit/velvet-provider.wit",
        imports: { default: async },
        exports: { default: async },
    });
}

pub mod scraper {
    wasmtime::component::bindgen!({
        world: "scraper-plugin",
        path: "../../wit/velvet-provider.wit",
        imports: { default: async },
        exports: { default: async },
        with: {
            "velvet:provider/http": super::catalog::velvet::provider::http,
            "velvet:provider/types": super::catalog::velvet::provider::types,
        },
    });
}

pub mod debrid {
    wasmtime::component::bindgen!({
        world: "debrid-plugin",
        path: "../../wit/velvet-provider.wit",
        imports: { default: async },
        exports: { default: async },
        with: {
            "velvet:provider/http": super::catalog::velvet::provider::http,
            "velvet:provider/types": super::catalog::velvet::provider::types,
        },
    });
}

pub use catalog::velvet::provider::http as wit_http;
pub use catalog::velvet::provider::types as wit_types;

/// `velvet:provider@0.2.0`.
pub mod v2 {
    pub mod evidence {
        wasmtime::component::bindgen!({
            world: "evidence-plugin",
            path: "../../wit/velvet-provider-v2.wit",
            imports: { default: async },
            exports: { default: async },
        });
    }

    pub mod scraper {
        wasmtime::component::bindgen!({
            world: "scraper-plugin",
            path: "../../wit/velvet-provider-v2.wit",
            imports: { default: async },
            exports: { default: async },
            with: {
                "velvet:provider/http": super::evidence::velvet::provider::http,
                "velvet:provider/types": super::evidence::velvet::provider::types,
            },
        });
    }

    pub mod debrid {
        wasmtime::component::bindgen!({
            world: "debrid-plugin",
            path: "../../wit/velvet-provider-v2.wit",
            imports: { default: async },
            exports: { default: async },
            with: {
                "velvet:provider/http": super::evidence::velvet::provider::http,
                "velvet:provider/types": super::evidence::velvet::provider::types,
            },
        });
    }

    #[allow(unused_imports)]
    pub use evidence::exports::velvet::provider::evidence_provider as wit_evidence;
    #[allow(unused_imports)]
    pub use evidence::velvet::provider::http as wit_http;
    #[allow(unused_imports)]
    pub use evidence::velvet::provider::types as wit_types;
    #[allow(unused_imports)]
    pub use scraper::exports::velvet::provider::scraper_provider as wit_scraper;
    #[allow(unused_imports)]
    pub use debrid::exports::velvet::provider::debrid_provider as wit_debrid;
}
