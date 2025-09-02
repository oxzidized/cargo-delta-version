# cargo-delta-version
Simple tool to modify the version in the current project's `Cargo.toml` manifest file. The default is to increment the patch number by one while preserving prerelease/build metadata. One can also set an explicit version using the `--set/-s` argument. This value is validated based on the regex provided at https://semver.org.
