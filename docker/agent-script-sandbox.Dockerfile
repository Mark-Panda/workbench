FROM node:24.16.0-alpine3.22

RUN apk add --no-cache coreutils python3

# No credentials, image volumes or application files are supplied to this image.
USER 65534:65534
WORKDIR /tmp
