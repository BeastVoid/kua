fn main() {
    let config = slint_build::CompilerConfiguration::new()
        // Compiled into the binary, from `lang/<language>/LC_MESSAGES/kua.po`.
        .with_bundled_translations("lang")
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    slint_build::compile_with_config("ui/main.slint", config)
        .expect("failed to compile the user interface");
}
