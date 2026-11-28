//! Wasmtime Component Model bindings for `wit/velvet-provider.wit`.
//!
//! All three worlds import the same `velvet:provider/http` + `types`
//! interfaces, so the scraper and debrid bindings reuse the catalog module's
//! generated types via `with`, which lets one `Host` impl serve every plugin.

pub mod catalog {
    wasmtime::component::bindgen!({
        world: "catalog-plugin",
        path: "../../wit",
        imports: { default: async },
        exports: { default: async },
    });
}

pub mod scraper {
    wasmtime::component::bindgen!({
        world: "scraper-plugin",
        path: "../../wit",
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
        path: "../../wit",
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
