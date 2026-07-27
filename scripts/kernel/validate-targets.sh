#!/usr/bin/env bash

set -euo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo_dir=$(cd -- "$script_dir/../.." && pwd)
targets_file=${1:-"$repo_dir/kernel/targets/targets.json"}
schema_file="$repo_dir/kernel/targets/schema.json"

jq empty "$schema_file"
jq --exit-status '
    .schema == 1 and
    (.targets | type == "array" and length > 0) and
    (([.targets[].id] | length) == ([.targets[].id] | unique | length)) and
    all(.targets[];
        (.id | test("^[a-z0-9][a-z0-9._-]+$")) and
        (.stream | type == "string" and length > 0) and
        .architecture == "x86_64" and
        (.kernel.package | type == "string" and length > 0) and
        (.kernel.version | type == "string" and length > 0) and
        (.kernel.release | type == "string" and length > 0) and
        (.kernel.headers_package == (.kernel.package + "-headers")) and
        (.kernel.headers_version == .kernel.version) and
        (.kernel.headers_sha256 | test("^[a-f0-9]{64}$")) and
        (.toolchain.gcc | type == "string" and length > 0) and
        (.toolchain.binutils | type == "string" and length > 0) and
        (.toolchain.make | type == "string" and length > 0) and
        (.toolchain.pahole | type == "string" and length > 0) and
        (.toolchain.python | type == "string" and length > 0) and
        (.builder.base_image | test("@sha256:[a-f0-9]{64}$")) and
        (.builder.holo_keyring_url | test("^https://")) and
        (.builder.holo_keyring_sha256 | test("^[a-f0-9]{64}$"))
    )
' "$targets_file" >/dev/null

printf 'validated %s\n' "$targets_file"
