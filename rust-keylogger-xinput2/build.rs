// Kod keyloggera od migracji na evdev nie używa już X11/XInput2 — linkowanie
// -lX11/-lXi zostawiało wymóg libx11-dev i wywalało buildy statyczne (musl:
// brak libX11.a). Zostawiamy pusty build.rs, bo Cargo go oczekuje.
fn main() {}
