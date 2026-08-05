# DISARM Companion

[![CI](https://github.com/glslang/binja-disarm-companion/actions/workflows/ci.yml/badge.svg)](https://github.com/glslang/binja-disarm-companion/actions/workflows/ci.yml)

DISARM Companion imports the analysis produced by [DISARM](http://newosxbook.com/tools/disarm.html) into Binary Ninja ARM, Thumb, and AArch64 views.

Generate a companion by applying a matcher file with DISARM:

```sh
JMATCHERS=/path/to/xnu.matchers disarm /path/to/kernelcache
```

DISARM writes a companion whose records use this format:

```text
0xfffffff007976f88|_vnode_pager_ops
0xfffffff0083375a8|_sysctl.kern.threadname_handler
0xfffffff007e68000|_func_0xfffffff007e68000
```

Use **Plugins > DISARM Companion > Import Companion...** to select that generated file. Matcher-derived names in code and data regions become user symbols. `_func_0x...` records create user functions but do not add redundant placeholder labels. If the BinaryView has been rebased, the importer compares direct and translated address coverage and chooses the better mapping automatically.

Conventional `nm` symbol maps remain accepted as a secondary input format.

## Build

The Binary Ninja Rust bindings require Rust 1.91 or newer, Clang, CMake, and a local Binary Ninja installation. The dependency revision is pinned to the API revision shipped with the development environment used for this plugin.

```sh
cargo build --release
```

The bindings normally discover Binary Ninja from its last-run file or default install location. Override that location when necessary:

```sh
BINARYNINJADIR=/path/to/binaryninja cargo build --release
```

Install the resulting dynamic library from `target/release/` in the Binary Ninja user plugins directory and restart Binary Ninja.

## Development

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

The Binary Ninja integration test is ignored by default because it requires an activated headless license. Run it explicitly with:

```sh
cargo test imports_a_companion_record_into_a_binary_ninja_view -- --ignored --nocapture
```

That test initializes Binary Ninja headlessly, loads the Rust test executable as a real `BinaryView`, imports a companion record, and verifies the resulting symbol through the Binary Ninja core API. It does not require the Binary Ninja UI or a separate plugin CLI.

## License

MIT. See [LICENSE](LICENSE).
