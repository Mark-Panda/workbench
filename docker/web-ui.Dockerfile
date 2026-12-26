# syntax=docker/dockerfile:1.7

FROM node:24.16.0-alpine3.22 AS builder
WORKDIR /workspace

RUN corepack enable && npm config set registry https://registry.npmmirror.com

COPY package.json pnpm-lock.yaml pnpm-workspace.yaml ./
COPY packages/workbench-ui ./packages/workbench-ui
COPY apps/web ./apps/web
COPY apps/desktop/package.json ./apps/desktop/package.json

RUN pnpm install --frozen-lockfile --registry=https://registry.npmmirror.com \
    && VITE_API_BASE_URL="" pnpm --filter @ai-workbench/web build

FROM nginx:latest AS runtime
COPY docker/nginx/default.conf /etc/nginx/conf.d/default.conf
COPY --from=builder /workspace/apps/web/dist /usr/share/nginx/html
EXPOSE 80
