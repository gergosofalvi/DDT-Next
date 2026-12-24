fn main() {
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent".into())
        .with_bundled_translations("lang")
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    slint_build::compile_with_config("ui/app.slint", config).expect("slint compile");
    println!("cargo:rerun-if-changed=lang");

    // A release build knows its tag: v0.5.0-beta.1 has the Cargo version 0.5.0
    println!("cargo:rerun-if-env-changed=GITHUB_REF_NAME");
    let cargo = std::env::var("CARGO_PKG_VERSION").expect("version");
    let version = std::env::var("GITHUB_REF_NAME")
        .ok()
        .and_then(|t| t.strip_prefix('v').map(str::to_string))
        .filter(|t| *t == cargo || t.starts_with(&format!("{cargo}-")))
        .unwrap_or(cargo);
    println!("cargo:rustc-env=DDT_NEXT_VERSION={version}");
}
