FROM golang:1.25-alpine@sha256:1ae0735f00daffa3aaf1363a5184c0d2dc55c78e3db4ec70241cdac97bf84b59 AS build
WORKDIR /src
COPY go.* ./
RUN go mod download
COPY main.go .
RUN CGO_ENABLED=0 go build -mod=readonly -o /inventory .
FROM scratch
COPY --from=build /inventory /inventory
USER 65532:65532
ENTRYPOINT ["/inventory"]
