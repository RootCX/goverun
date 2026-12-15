FROM node:22-bookworm-slim@sha256:bb1bfa8eeb0ecbb463fc52f1b689d147b73f53cc57ab6cf0d22eb27504e27070 AS base
RUN apt-get update && apt-get install -y --no-install-recommends openssl ca-certificates && rm -rf /var/lib/apt/lists/*
WORKDIR /app

FROM base AS build
COPY package*.json schema.prisma ./
RUN npm ci --no-audit --no-fund && npx --no-install prisma generate --schema schema.prisma && npm prune --omit=dev --ignore-scripts

FROM base
COPY --from=build /app/node_modules ./node_modules
COPY server.mjs pooled.mjs ./
USER 65532:65532
CMD ["node", "server.mjs"]
