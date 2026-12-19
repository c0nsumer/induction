# Both base images are named by digest, so a rebuild starts from the same
# ones. Dependabot (.github/dependabot.yml) proposes the newer digests.
FROM rust:1-slim-trixie@sha256:996ea1f6b13cbc7c6af06cca5e109a178aadc9717bfcd58ca64240f9bbc15e7c AS builder

WORKDIR /build

# cmake and a C compiler are for aws-lc-sys (TLS) and for SQLite, which is
# compiled in (the `bundled-sqlite` feature), so the image needs no SQLite
# of its own.
RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential \
    cmake \
    && rm -rf /var/lib/apt/lists/*

# The repository isn't copied in, so the version's commit comes from here:
#   docker build --build-arg GIT_HASH=$(git rev-parse HEAD) -t induction .
# Without it, `induction --version` shows the version number alone.
ARG GIT_HASH
ENV GIT_HASH=${GIT_HASH}

COPY Cargo.toml Cargo.lock build.rs ./
# Cargo.toml names the benchmark, so cargo wants the file to be there
COPY benches ./benches
COPY src ./src
# The license texts are compiled in
COPY COPYING ./
COPY licenses ./licenses

# `cargo auditable` puts the list of Rust libraries and their versions in
# the binary (a few kilobytes), so a scanner can check the image for
# libraries with known vulnerabilities.
RUN cargo install --locked cargo-auditable@0.7.8
RUN cargo auditable build --release --locked --features bundled-sqlite

# An empty folder for the database, to hand to the user the server runs as
RUN mkdir /data

# No shell, no package manager, and nothing else to run: the C library,
# certificates for the Garmin, intervals.icu, and Ride with GPS clients, and the
# program.
FROM gcr.io/distroless/cc-debian13:nonroot@sha256:147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd

COPY --from=builder /build/target/release/induction /usr/local/bin/induction
COPY --from=builder --chown=1000:1000 /data /data
# Induction's license, and those of what is compiled into it
COPY COPYING licenses/rust-libraries.txt /usr/share/doc/induction/
COPY src/vendor/maplibre-gl-4.3.2/LICENSE.txt /usr/share/doc/induction/maplibre-gl.txt
COPY src/vendor/pmtiles-4.4.0/LICENSE /usr/share/doc/induction/pmtiles.txt
COPY src/vendor/noto-sans-5.3.1/LICENSE /usr/share/doc/induction/noto-sans.txt
COPY src/vendor/noto-sans-mono-5.3.1/LICENSE /usr/share/doc/induction/noto-sans-mono.txt

# Not root. A number, not a name, so that `docker run --user` and
# Kubernetes' runAsNonRoot can tell. 1000 is the first user on most Linux
# machines, which is who owns a folder mounted at /data there. Anyone else:
#   docker run --user "$(id -u):$(id -g)" ...
USER 1000:1000

VOLUME /data
EXPOSE 8080

# The defaults of --db and --host in here, for every command
ENV INDUCTION_DB=/data/induction.sqlite3 INDUCTION_HOST=0.0.0.0

ENTRYPOINT ["/usr/local/bin/induction"]
# The program's own defaults otherwise, so every optional part is off. To turn
# some on, give the command: docker run ... induction serve --inspect --upload
CMD ["serve"]

# Listening on 0.0.0.0, nothing can be written through the web until a
# passphrase is set (see "Write access" in docs/web.md):
#  - ENV INDUCTION_PASSPHRASE     unset
#
