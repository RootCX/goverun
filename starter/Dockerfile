FROM node:22-bookworm-slim@sha256:bb1bfa8eeb0ecbb463fc52f1b689d147b73f53cc57ab6cf0d22eb27504e27070 AS build
WORKDIR /app
COPY package.json package-lock.json ./
RUN --mount=type=cache,target=/root/.npm npm ci --ignore-scripts --no-audit --no-fund
COPY . .
RUN --network=none npm run build \
    && tar --sort=name --mtime=@0 -C dist -czf frontend.tar.gz . \
    && tar --mtime=@0 -cf /release.tar manifest.json frontend.tar.gz

FROM scratch
COPY --from=build /release.tar /
