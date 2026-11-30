FROM nixos/nix:2.34.9-arm64@sha256:70f0c963e96e9ea584c0bc29584c6daacd0d1f762a2e36a00bab5a8ddb146aff AS native-builder

FROM native-builder AS boot-builder
COPY vm-boot /source/vm-boot
COPY host-control /source/host-control
COPY recovery-audit /source/recovery-audit
RUN set -eu; \
    output=$(nix-build /source/vm-boot/linux-build.nix --no-out-link \
        --option sandbox false --max-jobs 1 --option cores 1); \
    mkdir -p /runtime/nix/store /runtime/opt/lab; \
    closure=/runtime/opt/lab/native-boot-closure.txt; \
    nix-store --query --requisites "$output" > "$closure"; \
    while IFS= read -r path; do \
        case "$path" in /nix/store/*) cp -a "$path" /runtime/nix/store/ ;; *) exit 1 ;; esac; \
    done < "$closure"; \
    ln -s "$output/bin/ducklab-vm-boot" /runtime/opt/lab/ducklab-vm-boot; \
    sha256sum "$output/bin/ducklab-vm-boot" > /runtime/opt/lab/native-boot.sha256; \
    ln -s "$output/bin/ducklab-history" /runtime/opt/lab/ducklab-history; \
    sha256sum "$output/bin/ducklab-history" > /runtime/opt/lab/native-history.sha256; \
    nix-store --gc

FROM native-builder AS archive-builder
COPY guest-archive/CMakeLists.txt guest-archive/archive.cpp guest-archive/archive.hpp guest-archive/main.cpp guest-archive/tests.cpp guest-archive/linux-build.nix guest-archive/runtime-bundle.nix /source/guest-archive/
RUN set -eu; \
    output=$(nix-build /source/guest-archive/runtime-bundle.nix --out-link /owned-runtime-bundle \
        --option sandbox false --max-jobs 1 --option cores 1); \
    mkdir -p /guest-archive-package; \
    cp "$output"/runtime.tar.gz "$output"/runtime-closure.txt "$output"/manifest.json "$output"/runtime.sha256 /guest-archive-package/; \
    nix-store --gc

FROM ubuntu:24.04@sha256:9c7f200c07e3d4a03e7249d2c16bf66a51120fb876aa2242cf31451412543289 AS python-runtime
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
    qemu-system-arm qemu-efi-aarch64 qemu-utils cloud-image-utils openssh-client \
    python3 python3-venv ca-certificates procps \
 && rm -rf /var/lib/apt/lists/*
ADD --checksum=sha256:50e24e1fb79e89116e939d90aa7738f7af48c442fa1bc2510131e0b39c50348e https://cloud-images.ubuntu.com/noble/20261017/noble-server-cloudimg-arm64.img /opt/base.qcow2
RUN python3 -m venv /opt/venv && /opt/venv/bin/pip install --no-cache-dir duckdb==1.5.5 \
 && mkdir -p /opt/wheels /opt/duckdb_extensions \
 && /opt/venv/bin/pip download --no-deps duckdb==1.5.5 -d /opt/wheels
RUN /opt/venv/bin/python -c "import duckdb; c=duckdb.connect(); c.execute(\"SET extension_directory='/opt/duckdb_extensions'\"); c.execute(\"INSTALL quack FROM 'https://extensions.duckdb.org'\"); c.execute('LOAD quack')" \
 && tar czf /opt/extensions.tar.gz -C /opt duckdb_extensions
ARG ZFS_PACKAGE_VERSION=2.2.2-0ubuntu9.5
RUN apt-get update && mkdir -p /opt/zfs-debs && cd /opt/zfs-debs \
 && apt-get download zfsutils-linux=${ZFS_PACKAGE_VERSION} libnvpair3linux=${ZFS_PACKAGE_VERSION} libuutil3linux=${ZFS_PACKAGE_VERSION} libzfs4linux=${ZFS_PACKAGE_VERSION} libzpool5linux=${ZFS_PACKAGE_VERSION} \
 && tar czf /opt/zfs-debs.tar.gz -C /opt/zfs-debs . \
 && tar czf /opt/python-runtime.tar.gz -C /opt venv \
 && rm -rf /var/lib/apt/lists/*
ARG LOCAL_UID=1000
RUN if ! getent passwd "${LOCAL_UID}" >/dev/null; then useradd --no-create-home --uid "${LOCAL_UID}" labctl; fi
RUN printf '%s  %s\n' \
    '41b2b9292bfb860c5ca8c5f818f9dd7a2c6bc24f9c750cffbc3169286fe59f08' '/opt/duckdb_extensions/v1.5.5/linux_arm64/quack.duckdb_extension' \
    'eba6e263e395a83966090f1f11ade63630b1b21422f0f2813858d179d42ea1e9' '/opt/duckdb_extensions/v1.5.5/linux_arm64/httpfs.duckdb_extension' | sha256sum --check -
COPY vm/boot.py /opt/lab/boot.py
COPY app /opt/lab/app
ENTRYPOINT ["python3", "/opt/lab/boot.py"]

FROM python-runtime AS native-runtime
COPY --from=boot-builder /runtime/ /
COPY recovery-audit /opt/lab/recovery-audit/
RUN sha256sum --check /opt/lab/native-boot.sha256 \
 && sha256sum --check /opt/lab/native-history.sha256 \
 && NODE=ducklab-primary DISK_GIB=8 /opt/lab/ducklab-vm-boot --plan > /dev/null
ENTRYPOINT ["/opt/lab/ducklab-vm-boot", "--run"]

FROM native-runtime AS native-archive-runtime
COPY --from=archive-builder /guest-archive-package/ /opt/lab/guest-archive/
COPY guest-archive/install-runtime.sh /opt/lab/guest-archive/install-runtime.sh
RUN --network=none cd /opt/lab/guest-archive \
 && sha256sum --check runtime.sha256 \
 && bash -n install-runtime.sh

FROM python-runtime AS default
