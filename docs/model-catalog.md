# Model catalog

ThisPi ships a bundled model list in `crates/pi-ai/models.json`. It restores cached lists from `models-store.json` and can refresh account model lists, Radius gateways, and llama.cpp through their own endpoints. `pi update --models` forces a refresh.

## Optional catalog server

Set `PI_CATALOG_URL` to the base URL of a compatible catalog server to enable remote overlays. ThisPi requests `GET <base>/api/models/providers/<id>?types=chat,image,classifier`. It uses `Last-Modified` to determine whether the overlay is newer than the bundled list, and stores `ETag` for revalidation. A `304` keeps the cached overlay. A `404` or `501` marks the overlay as unavailable. Without `PI_CATALOG_URL`, ThisPi skips requests to a catalog server and can still refresh models through the provider.

## Building an artifact

The [Model catalog workflow](../.github/workflows/model-catalog.yml) runs on manual dispatch and produces a downloadable `model-catalog` artifact.

1. The workflow finds the latest release tag and its `syncedCommit` in `docs/parity/upstream.json`. The minimum version is the oldest consecutive release with that same `syncedCommit`.
2. The generation job checks out upstream pi at that commit with read-only permissions and runs `npm run generate:model-catalog` and `npm run check:model-catalog`.
3. The packaging job uses `scripts/publish-model-catalog.mjs` to assemble `models/v1/index.json` and `models/v1/revisions/<sha256>/...`. To serve the artifact, deploy it to a catalog service that implements the provider endpoint above.

Test the packaging script locally with `node --test scripts/publish-model-catalog.test.mjs`.
