# yoriito-viss (vendored)

Protobuf definitions vendored unmodified from
[yoriito/yoriito-viss](https://github.com/yoriito/yoriito-viss).

- **Upstream:** <https://github.com/yoriito/yoriito-viss>
- **Version:** [v0.1.0](https://github.com/yoriito/yoriito-viss/releases/tag/v0.1.0)
  (commit [`6a65b87`](https://github.com/yoriito/yoriito-viss/commit/6a65b874ad7534c72e807b83eb4b140613debf79))
- **License:** Apache-2.0, see [LICENSE](LICENSE) and [NOTICE.md](NOTICE.md)

Only `proto/`, `LICENSE` and `NOTICE.md` are copied. The protos are compiled by
`databroker-proto/build.rs` when the `yoriito-viss` feature is enabled.

## Updating

```sh
TAG=v0.1.0
git clone --depth 1 --branch ${TAG} https://github.com/yoriito/yoriito-viss.git /tmp/yoriito-viss
rm -rf third_party/yoriito-viss/proto
cp -r /tmp/yoriito-viss/{proto,LICENSE,NOTICE.md} third_party/yoriito-viss/
rm -rf /tmp/yoriito-viss
```

Then update the version and commit links above. If files are ever modified
locally, mark them as changed.
