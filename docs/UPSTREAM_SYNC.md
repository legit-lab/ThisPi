# Upstream sync

| Reference | Revision observed on 2026-12-10 |
| --- | --- |
| Rust base, `yannelli` | [`3aa7d671d7108d5e1934352004bf19f96a73e740`](https://github.com/yannelli/pi-rust/commit/3aa7d671d7108d5e1934352004bf19f96a73e740), v0.12.45 |
| Behavioral reference, `pi-upstream` | [`earendil-works/pi`, `main`](https://github.com/earendil-works/pi/tree/b0e1f39b2432373757e0231e5e1d26ad30cf2227) from [upstream.json](parity/upstream.json) |
| Inherited sync pin | `531340f100c6b682a602657b699a0ac27d522c30`, v1.4.0, 2026-10-27 |
| Last inspected TypeScript HEAD | `b0e1f39b2432373757e0231e5e1d26ad30cf2227` |
| Latest TypeScript version tag observed | `v1.9.0` at `1a6ac0bd5f435e21e35f1f9314ac24765664820d` |

The sync pin is an ancestor of the inspected head. `git rev-list --count <pin>..HEAD -- packages` returned 1,538. The existing scanner used its filtered range and reported 1,506 commits. No port landed in the bootstrap.

## Phase 2 provenance

- Rust commit `c36a15839336e29023ac2cc2e07a1c075bf4a83f` recorded the contiguous TypeScript sync at `531340f100c6b682a602657b699a0ac27d522c30` on 2026-10-27. The v1.4.0 **release tag** points at `4a080252f06caf63a525d7873c5d94d3c23887e0` from 2026-10-22. The `syncedVersion` label describes the release line.
- Rust v0.12.45 has later individual port markers as far as `642a705e11c6f2a3baafc76fb15399fd2187fd43` in the release comparison. The implementation combines these ports, intentional Rust differences, and open gaps. `531340f10` is the exact contiguous baseline supported by the project history. No subsequent single TypeScript revision describes the entire Rust tree.
- The release comparison uses the v1.9.0 tag at `1a6ac0bd5f435e21e35f1f9314ac24765664820d`. The separately fetched `main` snapshot was `2d39829e4ad0aaebe810b1fab7fe8aa6aa988058`. `xtask parity` uses its checkout HEAD for the comparison and `syncedCommit` for the start of the history range. The Phase 2 inventory leaves the sync pin intact. See [release reconciliation](PARITY.md#phase-2-release-comparison).

The [daily workflow](../.github/workflows/parity.yml) runs at 06:17 UTC and can run on demand. It checks out TypeScript Pi, hydrates model data, runs `cargo xtask parity`, and updates a parity report issue in the hosting repository. The schedule requires that workflow on the hosting repository's default branch. The local [parity playbook](parity/README.md) contains the equivalent report commands.

Phase 4 uses the v1.9.0 reference at `1a6ac0bd5f435e21e35f1f9314ac24765664820d` for the dynamic-tools example and shared extension behavior. Its Native host implements the Rust extension protocol v1 from the Rust base and SDK v0.5.28. The phase leaves the contiguous TypeScript anchor and individual upstream port markers unchanged. [Profile parity](PARITY.md#phase-4-native-profile)

For each candidate commit, record the full SHA, affected Rust modules, evidence, classification, and next action. Track documentation, tests, and maintenance separately from changes in shipped behavior. An agent can prepare a local branch and draft PR details once a migration task is scoped. Creating a remote branch or PR requires authorization. Advance `syncedCommit`, `syncedVersion`, and `syncedOn` after every preceding change is accounted for by verified ports or documented accepted differences.

On 2026-12-11, `git ls-remote` reported yannelli/pi-rust HEAD at `3aa7d671d7108d5e1934352004bf19f96a73e740`, the same Rust v0.12.45 commit used by ThisPi. TypeScript HEAD was `cf17cd677be238293f8bd9d9c8d84409213c09d1` and the newest observed tag was v1.9.1 at `85d8aa1104042064da11f68c1f77cbd931dbb769`. Source comparison found the selected profile, Bedrock retry, and custom update behaviors unchanged between v1.9.0 and v1.9.1. The focused test comparison and model preview use the v1.9.0 checkout. The contiguous sync pin is unchanged.
