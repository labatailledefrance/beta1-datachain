# syntax=docker/dockerfile:1
# Chaîne de données : construite sur l'image Rust durcie de Docker (dhi.io),
# exécutée sur l'image « static » avec glibc : ni shell, ni gestionnaire de
# paquets, non root. Le manifeste des sources est compilé dans `datachain` :
# le digest de l'image fixe les sources d'une publication (H-06).
FROM dhi.io/rust:1.100.1-debian13-dev@sha256:03c691a4ccdffe25fe82e22e8732cc33a2322d6ed4981ad51e6f7a9758c07326 AS construction
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/root/.cargo/registry \
    --mount=type=cache,target=/root/.cargo/git \
    cargo build --release --locked --bins \
 && mkdir -p /opt/datachain \
 && cp target/release/datachain target/release/chaine target/release/sources /opt/datachain/

FROM dhi.io/static:20250419-glibc-debian13@sha256:d0c4f2aa83bcc606bbad05545c3733ae4f78ce3fada63222df6ccecf08c4fb55
# `datachain` lance `chaine` à côté de lui : mêmes binaires, même dossier.
COPY --from=construction /opt/datachain /opt/datachain
# Utilisateur « nonroot » de l'image de base, explicite.
USER 65532:65532
ENTRYPOINT ["/opt/datachain/datachain"]
