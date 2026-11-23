[package]
name = "nautilus-client"
version = "0.1.0"
edition = "2024"
rust-version = "{{ rust_version }}"
{{ workspace_table }}
[lib]
path = "src/lib.rs"

[dependencies]
nautilus-core = { package = "nautilus-orm-core", version = "{{ nautilus_version }}" }
nautilus-connector = { package = "nautilus-orm-connector", version = "{{ nautilus_version }}" }
nautilus-dialect = { package = "nautilus-orm-dialect", version = "{{ nautilus_version }}" }
nautilus-engine = { package = "nautilus-orm-engine", version = "{{ nautilus_version }}" }
nautilus-protocol = { package = "nautilus-orm-protocol", version = "{{ nautilus_version }}" }
nautilus-schema = { package = "nautilus-orm-schema", version = "{{ nautilus_version }}" }
nautilus-events-macros = "{{ nautilus_version }}"

tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
futures = "0.3"
async-stream = "0.3"

serde = { version = "1", features = ["derive"] }
serde_json = "1.0"

time = { version = "0.3", default-features = false, features = ["std"] }
uuid = { version = "1.0", features = ["v4"] }
rust_decimal = "1.35"
