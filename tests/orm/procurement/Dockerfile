FROM node:22-bookworm-slim@sha256:bb1bfa8eeb0ecbb463fc52f1b689d147b73f53cc57ab6cf0d22eb27504e27070 AS base
RUN apt-get update && apt-get install -y --no-install-recommends openssl ca-certificates && rm -rf /var/lib/apt/lists/*
WORKDIR /app
ENV NEXT_TELEMETRY_DISABLED=1
COPY package*.json schema.prisma ./
RUN --mount=type=cache,target=/root/.npm npm ci --no-audit --no-fund && npx --no-install prisma generate
FROM base AS migration
USER node
ENTRYPOINT ["node","node_modules/prisma/build/index.js","db","push","--skip-generate"]

FROM base AS build
COPY app ./app
RUN npx --no-install next build --webpack
USER node
CMD ["node","node_modules/next/dist/bin/next","start","--port","8080"]
