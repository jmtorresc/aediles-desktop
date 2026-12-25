# Cargo compila el binario; build.rs mete los GResources en el ejecutable y Meson le pasa
# las rutas de instalación por el entorno.

cargo_bin = find_program('cargo')
cargo_opt = ['--manifest-path', meson.project_source_root() / 'Cargo.toml']
cargo_opt += ['--target-dir', meson.project_build_root() / 'target']
cargo_env = ['AEDILES_LOCALEDIR=' + get_option('prefix') / get_option('localedir')]

if get_option('offline')
  # Flatpak sin red: CARGO_HOME (del manifiesto) apunta a los crates descargados de antemano
  # (build-aux/flatpak-cargo-sources.py)
  cargo_opt += ['--offline', '--locked']
else
  cargo_env += ['CARGO_HOME=' + meson.project_build_root() / 'cargo-home']
endif

if get_option('buildtype') == 'release'
  cargo_opt += ['--release']
  rust_target = 'release'
else
  rust_target = 'debug'
endif

cargo_build = custom_target(
  'cargo-build',
  build_by_default: true,
  build_always_stale: true,
  output: meson.project_name(),
  console: true,
  install: true,
  install_dir: get_option('bindir'),
  command: [
    'env', cargo_env,
    cargo_bin, 'build', cargo_opt, '-p', meson.project_name(),
    '&&', 'cp', meson.project_build_root() / 'target' / rust_target / meson.project_name(), '@OUTPUT@',
  ],
)

test(
  'cargo-test',
  cargo_bin,
  args: ['test', '--workspace', cargo_opt],
  env: cargo_env,
  timeout: 600,
)
