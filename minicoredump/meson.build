project(
    'minicoredump',
    'c',
    default_options: [
        'c_std=c99',
        'warning_level=2',
    ],
)

executable(
    'minicoredump',
    'minicoredump.c',
    install: true,
)

executable(
    'crash',
    'crash.c',
)

install_data(
    'minicoredump.sysctl.conf',
    install_dir: get_option('datadir') / 'minicoredump',
)
