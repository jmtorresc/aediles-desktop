application_id = 'com.jamonete.Aediles'

scalable_dir = 'hicolor' / 'scalable' / 'apps'
install_data(
  scalable_dir / ('@0@.svg').format(application_id),
  install_dir: get_option('datadir') / 'icons' / scalable_dir
)

symbolic_dir = 'hicolor' / 'symbolic' / 'apps'
install_data(
  symbolic_dir / ('@0@-symbolic.svg').format(application_id),
  install_dir: get_option('datadir') / 'icons' / symbolic_dir
)

# Dibujo simplificado para los tamaños pequeños
small_dir = 'hicolor' / '32x32' / 'apps'
install_data(
  small_dir / ('@0@.svg').format(application_id),
  install_dir: get_option('datadir') / 'icons' / small_dir
)
