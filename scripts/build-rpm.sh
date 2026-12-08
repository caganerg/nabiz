#!/bin/sh
# Builds a Fedora/RHEL package from a release build:
#   target/rpm/nabiz-<version>-1.<dist>.<arch>.rpm
#
# Needs only cargo and rpmbuild (rpm-build). rpmbuild finds the glibc
# symbol versions the binary uses and lists them as requirements, so the
# package states the oldest glibc it really runs on: dnf refuses it on a
# system that is too old.
set -eu
umask 022
cd "$(dirname "$0")/.."

name=nabiz
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
out=target/rpm

command -v rpmbuild >/dev/null || {
    echo "build-rpm: rpmbuild bulunamadı (sudo dnf install rpm-build)" >&2
    exit 1
}

cargo build --release --locked

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
spec="$work/$name.spec"

cat >"$spec" <<'EOF'
# The binary is built (and stripped) by cargo before rpmbuild runs, so
# there is nothing to build here and no debug info to split off.
%global debug_package %{nil}
%global _build_id_links none
# No %changelog to take a build date from; Git history is the changelog.
%global source_date_epoch_from_changelog 0

Name:           nabiz
Version:        %{pkg_version}
Release:        1%{?dist}
Summary:        Intel işlemciler için sade, sakin bir terminal monitörü
License:        MIT
URL:            https://github.com/caganerg/nabiz
ExclusiveArch:  %{pkg_arch}

%description
Çekirdek başına CPU kullanımını, her çekirdeğin sıcaklığını (coretemp),
RAM, swap ve disk kullanımını tek ekranda gösterir. Süreç listesi yoktur.

%install
install -Dm755 %{src}/target/release/nabiz %{buildroot}%{_bindir}/nabiz
install -Dm644 %{src}/LICENSE %{buildroot}%{_licensedir}/nabiz/LICENSE
install -Dm644 %{src}/README.md %{buildroot}%{_docdir}/nabiz/README.md

%files
%license %{_licensedir}/nabiz/LICENSE
%doc %{_docdir}/nabiz/README.md
%{_bindir}/nabiz
EOF

mkdir -p "$out"
rpmbuild -bb "$spec" \
    --define "_topdir $work/rpmbuild" \
    --define "_rpmdir $PWD/$out" \
    --define "_build_name_fmt %%{NAME}-%%{VERSION}-%%{RELEASE}.%%{ARCH}.rpm" \
    --define "src $PWD" \
    --define "pkg_version $version" \
    --define "pkg_arch $(rpm -E %_arch)"
