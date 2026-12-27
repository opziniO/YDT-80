#!/usr/bin/env bash
set -euo pipefail

CARGO_VER="$(grep '^version' Cargo.toml | head -1 | cut -d'"' -f2 || true)"
VERSION="${1:-${CARGO_VER:-1.0.0}}"
VERSION="${VERSION#v}"
VERSION="${VERSION#V}"
PKG_NAME="kelime-oyunu-pardus"
BIN_NAME="kelime-oyunu"
ARCH="amd64"
WORK_DIR="build_deb_work/${PKG_NAME}_${VERSION}_${ARCH}"
OUT_DEB="${PKG_NAME}_${VERSION}_${ARCH}.deb"

echo "[1/4] Rust release derlemesi basliyor (v${VERSION})..."
cargo build --release

echo "[2/4] .deb klasor yapisi hazirlaniyor..."
rm -rf build_deb_work
mkdir -p \
  "${WORK_DIR}/DEBIAN" \
  "${WORK_DIR}/usr/bin" \
  "${WORK_DIR}/usr/share/${BIN_NAME}/assets/badges" \
  "${WORK_DIR}/usr/share/${BIN_NAME}/assets/fonts" \
  "${WORK_DIR}/usr/share/applications" \
  "${WORK_DIR}/usr/share/pixmaps" \
  "${WORK_DIR}/usr/share/icons/hicolor/256x256/apps" \
  "${WORK_DIR}/usr/share/icons/hicolor/128x128/apps" \
  "${WORK_DIR}/usr/share/icons/hicolor/48x48/apps" \
  "${WORK_DIR}/etc/systemd/user" \
  "${WORK_DIR}/etc/polkit-1/rules.d"

cp packaging/DEBIAN/control "${WORK_DIR}/DEBIAN/control"
sed -i "s/^Version:.*/Version: ${VERSION}/" "${WORK_DIR}/DEBIAN/control"
cp packaging/DEBIAN/postinst "${WORK_DIR}/DEBIAN/postinst"
cp packaging/DEBIAN/prerm "${WORK_DIR}/DEBIAN/prerm"
cp packaging/DEBIAN/postrm "${WORK_DIR}/DEBIAN/postrm"
chmod 0644 "${WORK_DIR}/DEBIAN/control"
chmod 0755 "${WORK_DIR}/DEBIAN/postinst" "${WORK_DIR}/DEBIAN/prerm" "${WORK_DIR}/DEBIAN/postrm"

cp "target/release/${BIN_NAME}" "${WORK_DIR}/usr/bin/${BIN_NAME}"
cp packaging/bin/kelime-oyunu-autolaunch "${WORK_DIR}/usr/bin/kelime-oyunu-autolaunch"
chmod 0755 "${WORK_DIR}/usr/bin/${BIN_NAME}" "${WORK_DIR}/usr/bin/kelime-oyunu-autolaunch"

cp -r assets/* "${WORK_DIR}/usr/share/${BIN_NAME}/assets/"
rm -f "${WORK_DIR}/usr/share/${BIN_NAME}/assets/fonts/FONT_BURAYA_KOY.txt"
# Coklu kullanici kurulumunda tum kullanicilarin varliklari okuyabilmesini garanti et
find "${WORK_DIR}/usr/share/${BIN_NAME}/assets" -type d -exec chmod 0755 {} +
find "${WORK_DIR}/usr/share/${BIN_NAME}/assets" -type f -exec chmod 0644 {} +

ICON_SRC="assets/icon.png"
if [ ! -f "${ICON_SRC}" ]; then
  ICON_SRC="assets/badges/2026.png"
fi
if [ ! -s "${ICON_SRC}" ]; then
  echo "HATA: Uygulama ikonu bulunamadi veya bos: ${ICON_SRC}" >&2
  exit 1
fi

cp "${ICON_SRC}" "${WORK_DIR}/usr/share/pixmaps/${BIN_NAME}.png"
chmod 0644 "${WORK_DIR}/usr/share/pixmaps/${BIN_NAME}.png"

resize_icon() {
  local size="$1"
  local dest="$2"
  if command -v convert >/dev/null 2>&1; then
    convert "${ICON_SRC}" -resize "${size}x${size}" "${dest}"
  elif command -v python3 >/dev/null 2>&1 && python3 -c "import PIL" >/dev/null 2>&1; then
    python3 -c "from PIL import Image; im=Image.open('${ICON_SRC}'); im.resize((${size},${size})).save('${dest}')"
  else
    cp "${ICON_SRC}" "${dest}"
  fi
  chmod 0644 "${dest}"
}

resize_icon 256 "${WORK_DIR}/usr/share/icons/hicolor/256x256/apps/${BIN_NAME}.png"
resize_icon 128 "${WORK_DIR}/usr/share/icons/hicolor/128x128/apps/${BIN_NAME}.png"
resize_icon 48 "${WORK_DIR}/usr/share/icons/hicolor/48x48/apps/${BIN_NAME}.png"

cp packaging/desktop/kelime-oyunu.desktop "${WORK_DIR}/usr/share/applications/kelime-oyunu.desktop"
cp packaging/systemd/kelime-oyunu-teneffus.service "${WORK_DIR}/etc/systemd/user/"
cp packaging/systemd/kelime-oyunu-teneffus.timer "${WORK_DIR}/etc/systemd/user/"
cp packaging/polkit/49-ydt80-poweroff.rules "${WORK_DIR}/etc/polkit-1/rules.d/"
chmod 0644 "${WORK_DIR}/usr/share/applications/kelime-oyunu.desktop"
chmod 0644 "${WORK_DIR}/etc/systemd/user/kelime-oyunu-teneffus."*
chmod 0644 "${WORK_DIR}/etc/polkit-1/rules.d/49-ydt80-poweroff.rules"

echo "[3/4] .deb paketi olusturuluyor..."
dpkg-deb --build --root-owner-group "${WORK_DIR}" "${OUT_DEB}"
rm -rf build_deb_work

echo "[4/4] Tamamlandi: ${OUT_DEB}"
dpkg-deb --info "${OUT_DEB}"
ls -lh "${OUT_DEB}"
