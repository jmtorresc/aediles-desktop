desktop_file = i18n.merge_file(
        input: 'com.jamonete.Aediles.desktop.in',
       output: 'com.jamonete.Aediles.desktop',
         type: 'desktop',
       po_dir: '../po',
      install: true,
  install_dir: get_option('datadir') / 'applications'
)

desktop_utils = find_program('desktop-file-validate', required: false)
if desktop_utils.found()
  test('Validate desktop file', desktop_utils, args: [desktop_file])
endif

appstream_file = i18n.merge_file(
        input: 'com.jamonete.Aediles.metainfo.xml.in',
       output: 'com.jamonete.Aediles.metainfo.xml',
       po_dir: '../po',
      install: true,
  install_dir: get_option('datadir') / 'metainfo'
)

appstreamcli = find_program('appstreamcli', required: false, disabler: true)
test('Validate appstream file', appstreamcli,
     args: ['validate', '--no-net', '--explain', appstream_file])

install_data('com.jamonete.Aediles.gschema.xml',
  install_dir: get_option('datadir') / 'glib-2.0' / 'schemas'
)

compile_schemas = find_program('glib-compile-schemas', required: false, disabler: true)
test('Validate schema file',
     compile_schemas,
     args: ['--strict', '--dry-run', meson.current_source_dir()])


# Proveedor de búsqueda de GNOME Shell (Flatpak exporta este directorio)
install_data('com.jamonete.Aediles.search-provider.ini',
  install_dir: get_option('datadir') / 'gnome-shell' / 'search-providers'
)

# Licencias: la de Aediles y el inventario de las bibliotecas de terceros con sus textos
# (build-aux/third-party-licenses.py lo escribe a partir de third-party-licenses.json)
licenses_dir = get_option('datadir') / 'licenses' / meson.project_name()
install_data('../COPYING', install_dir: licenses_dir)
custom_target(
  'third-party-licenses',
  input: 'third-party-licenses.json',
  output: 'THIRD-PARTY-LICENSES.txt',
  command: [
    find_program('python3'),
    meson.project_source_root() / 'build-aux' / 'third-party-licenses.py',
    '--text', 'linux', '@INPUT@', '@OUTPUT@',
  ],
  install: true,
  install_dir: licenses_dir,
)

service_conf = configuration_data()
service_conf.set('bindir', get_option('prefix') / get_option('bindir'))
configure_file(
  input: 'com.jamonete.Aediles.service.in',
  output: 'com.jamonete.Aediles.service',
  configuration: service_conf,
  install_dir: get_option('datadir') / 'dbus-1' / 'services'
)

subdir('icons')
