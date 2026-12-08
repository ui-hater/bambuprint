fn main() {
    println!("cargo:rerun-if-changed=shim/shim.cpp");
    println!("cargo:rerun-if-changed=shim/bambu_abi.hpp");
    // The plugin is built with GCC/libstdc++ (C++11 string ABI), so the shim must
    // be too: std::string and std::function cross the boundary by value.
    cc::Build::new()
        .cpp(true)
        .file("shim/shim.cpp")
        .flag("-std=c++17")
        .define("_GLIBCXX_USE_CXX11_ABI", "1")
        .warnings(true)
        .compile("bambushim");
    println!("cargo:rustc-link-lib=dylib=stdc++");
    println!("cargo:rustc-link-lib=dylib=dl");
}
