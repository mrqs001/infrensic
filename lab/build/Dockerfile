# Builder for static musl binaries with vendored libbpf, libelf and zlib.
FROM rust:1.99-alpine
RUN apk add --no-cache \
    clang llvm make musl-dev linux-headers elfutils-dev zlib-dev zlib-static \
    autoconf automake libtool pkgconf git m4 gettext-dev flex bison gawk \
    argp-standalone musl-fts-dev musl-obstack-dev \
    bash coreutils binutils file perl xz
# gettext-dev is needed for autopoint, but its libintl.h redirects gettext calls to
# GNU libintl, which a static musl link does not have. Put back musl's own header so
# libelf uses the gettext functions built into musl libc.
RUN apk fetch --no-cache -o /tmp musl-libintl \
 && tar -xzf /tmp/musl-libintl-*.apk -C /tmp usr/include/libintl.h \
 && cp /tmp/usr/include/libintl.h /usr/include/libintl.h \
 && rm -rf /tmp/musl-libintl-*.apk /tmp/usr
RUN rustup component add rustfmt clippy
