fn main() {
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent-dark".into())
        .embed_resources(slint_build::EmbedResourcesKind::EmbedFiles);
    slint_build::compile_with_config("ui/app.slint", config).expect("la interfaz no compila");
    println!("cargo:rerun-if-changed=installer/icon.ico");
    let mut resource = winresource::WindowsResource::new();
    resource.set_icon("installer/icon.ico").set("ProductName", "SpotyJGX").set("FileDescription", "SpotyJGX");
    resource.compile().expect("no se pudo incluir el ícono");
}
