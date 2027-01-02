# Published release checks (upstream history)

This fork has no release feed. The upstream release verifier and its pinned
minisign public key were removed together. For installation, see
[Homebrew and source builds](../README.md#installation). To check the current
checkout, run `scripts/verify_local.sh` as described in [Development](development.md#building).

The upstream verifier checked the tag against a source commit, verified the
signed manifest and selected binaries, and checked that release metadata had
not changed during the download. Its optional offline smoke test covered only
the binary version, static provider list, and extension policy. It did not
test installation, upgrades, interactive use, or live provider requests.

The [upstream release process](historical/releasing/upstream-release-process.md)
is retained as historical context.
