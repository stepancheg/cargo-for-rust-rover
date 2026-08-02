#!/bin/sh
# Assemble bin/ for RustRover's toolchain location.
set -eu

root="$(cd "$(dirname "$0")" && pwd)"
bin_dir="${root}/bin"
cargo_home="${CARGO_HOME:-${HOME}/.cargo}"
real_bin="${cargo_home}/bin"
real_cargo="${real_bin}/cargo"
real_rustc="${real_bin}/rustc"
real_rustfmt="${real_bin}/rustfmt"
real_rustup="${real_bin}/rustup"

for path in "${real_cargo}" "${real_rustc}" "${real_rustfmt}" "${real_rustup}"; do
    if [ ! -x "${path}" ]; then
        echo "error: not executable: ${path}" >&2
        exit 1
    fi
done

# Use the real compiler so a previous bin/ on PATH cannot recurse.
env RUSTC="${real_rustc}" "${real_cargo}" build --release \
    --manifest-path "${root}/Cargo.toml"

tmp_dir="$(mktemp -d "${TMPDIR:-/tmp}/cfrr-bin.XXXXXX")"
trap 'rm -rf "${tmp_dir}"' EXIT

# Only cargo is wrapped. rustc / rustfmt / rustup are the real tools.
cp "${root}/target/release/cargo-for-rust-rover" "${tmp_dir}/cargo"
chmod 755 "${tmp_dir}/cargo"
ln -s "${real_rustc}" "${tmp_dir}/rustc"
ln -s "${real_rustfmt}" "${tmp_dir}/rustfmt"
ln -s "${real_rustup}" "${tmp_dir}/rustup"

rm -rf "${bin_dir}"
mv "${tmp_dir}" "${bin_dir}"
trap - EXIT

echo "wrote ${bin_dir}"
