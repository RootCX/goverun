FROM debian:bookworm-slim@sha256:7b140f374b289a7c2befc338f42ebe6441b7ea838a042bbd5acbfca6ec875818 AS archive
WORKDIR /app
COPY manifest.json ./
RUN --network=none printf '<h1>Archive</h1>' > index.html \
    && tar --mtime=@0 -czf frontend.tar.gz index.html \
    && tar --mtime=@0 -cf /release.tar manifest.json frontend.tar.gz
FROM scratch
COPY --from=archive /release.tar /
