# Third-party licenses

Brainory is licensed under the Apache License 2.0 (see LICENSE and NOTICE).
It depends on the third-party packages below, each under its own license.
This report is generated from Cargo.lock and apps/settings/package-lock.json
by scripts/ops/public/licenses.py; every license was checked against
scripts/ops/public/license-policy.json.

Rows marked "build only" are tools used to build the settings site; they
are not part of the built site or the release package.

## Rust crates (319)

| Package | Version | License | Use |
| --- | --- | --- | --- |
| adler2 | 2.0.1 | 0BSD OR MIT OR Apache-2.0 | build or runtime |
| aead | 0.5.2 | MIT OR Apache-2.0 | build or runtime |
| aho-corasick | 1.1.4 | Unlicense OR MIT | build or runtime |
| allocator-api2 | 0.2.21 | MIT OR Apache-2.0 | build or runtime |
| anyhow | 1.0.103 | MIT OR Apache-2.0 | build or runtime |
| argon2 | 0.5.3 | MIT OR Apache-2.0 | build or runtime |
| async-trait | 0.1.89 | MIT OR Apache-2.0 | build or runtime |
| atoi | 2.0.0 | MIT | build or runtime |
| atomic-waker | 1.1.2 | Apache-2.0 OR MIT | build or runtime |
| autocfg | 1.5.1 | Apache-2.0 OR MIT | build or runtime |
| axum | 0.8.9 | MIT | build or runtime |
| axum-core | 0.5.6 | MIT | build or runtime |
| axum-macros | 0.5.1 | MIT | build or runtime |
| base64 | 0.22.1 | MIT OR Apache-2.0 | build or runtime |
| base64ct | 1.8.3 | Apache-2.0 OR MIT | build or runtime |
| bitflags | 2.11.1 | MIT OR Apache-2.0 | build or runtime |
| blake2 | 0.10.6 | MIT OR Apache-2.0 | build or runtime |
| block-buffer | 0.10.4 | MIT OR Apache-2.0 | build or runtime |
| bumpalo | 3.20.3 | MIT OR Apache-2.0 | build or runtime |
| byteorder | 1.5.0 | Unlicense OR MIT | build or runtime |
| bytes | 1.11.1 | MIT | build or runtime |
| cc | 1.2.63 | MIT OR Apache-2.0 | build or runtime |
| cfg-if | 1.0.4 | MIT OR Apache-2.0 | build or runtime |
| cfg_aliases | 0.2.1 | MIT | build or runtime |
| chacha20 | 0.10.2 | MIT OR Apache-2.0 | build or runtime |
| chacha20 | 0.9.1 | Apache-2.0 OR MIT | build or runtime |
| chacha20poly1305 | 0.10.1 | Apache-2.0 OR MIT | build or runtime |
| cipher | 0.4.4 | MIT OR Apache-2.0 | build or runtime |
| const-oid | 0.9.6 | Apache-2.0 OR MIT | build or runtime |
| cpufeatures | 0.2.17 | MIT OR Apache-2.0 | build or runtime |
| cpufeatures | 0.3.2 | MIT OR Apache-2.0 | build or runtime |
| crc | 3.4.0 | MIT OR Apache-2.0 | build or runtime |
| crc-catalog | 2.5.0 | MIT OR Apache-2.0 | build or runtime |
| crc32fast | 1.5.2 | MIT OR Apache-2.0 | build or runtime |
| crossbeam-queue | 0.3.12 | MIT OR Apache-2.0 | build or runtime |
| crossbeam-utils | 0.8.21 | MIT OR Apache-2.0 | build or runtime |
| crypto-common | 0.1.7 | MIT OR Apache-2.0 | build or runtime |
| data-encoding | 2.11.0 | MIT | build or runtime |
| der | 0.7.10 | Apache-2.0 OR MIT | build or runtime |
| deranged | 0.5.8 | MIT OR Apache-2.0 | build or runtime |
| digest | 0.10.7 | MIT OR Apache-2.0 | build or runtime |
| displaydoc | 0.2.6 | MIT OR Apache-2.0 | build or runtime |
| dotenvy | 0.15.7 | MIT | build or runtime |
| either | 1.16.0 | MIT OR Apache-2.0 | build or runtime |
| equivalent | 1.0.2 | Apache-2.0 OR MIT | build or runtime |
| errno | 0.3.14 | MIT OR Apache-2.0 | build or runtime |
| etcetera | 0.8.0 | MIT OR Apache-2.0 | build or runtime |
| event-listener | 5.4.2 | Apache-2.0 OR MIT | build or runtime |
| filetime | 0.2.29 | MIT/Apache-2.0 | build or runtime |
| find-msvc-tools | 0.1.9 | MIT OR Apache-2.0 | build or runtime |
| flate2 | 1.1.10 | MIT OR Apache-2.0 | build or runtime |
| flume | 0.11.1 | Apache-2.0/MIT | build or runtime |
| foldhash | 0.1.5 | Zlib | build or runtime |
| form_urlencoded | 1.2.2 | MIT OR Apache-2.0 | build or runtime |
| futures-channel | 0.3.32 | MIT OR Apache-2.0 | build or runtime |
| futures-core | 0.3.32 | MIT OR Apache-2.0 | build or runtime |
| futures-executor | 0.3.32 | MIT OR Apache-2.0 | build or runtime |
| futures-intrusive | 0.5.0 | MIT OR Apache-2.0 | build or runtime |
| futures-io | 0.3.32 | MIT OR Apache-2.0 | build or runtime |
| futures-macro | 0.3.32 | MIT OR Apache-2.0 | build or runtime |
| futures-sink | 0.3.32 | MIT OR Apache-2.0 | build or runtime |
| futures-task | 0.3.32 | MIT OR Apache-2.0 | build or runtime |
| futures-util | 0.3.32 | MIT OR Apache-2.0 | build or runtime |
| generic-array | 0.14.7 | MIT | build or runtime |
| getrandom | 0.2.17 | MIT OR Apache-2.0 | build or runtime |
| getrandom | 0.3.4 | MIT OR Apache-2.0 | build or runtime |
| getrandom | 0.4.2 | MIT OR Apache-2.0 | build or runtime |
| hashbrown | 0.15.5 | MIT OR Apache-2.0 | build or runtime |
| hashbrown | 0.17.1 | MIT OR Apache-2.0 | build or runtime |
| hashlink | 0.10.0 | MIT OR Apache-2.0 | build or runtime |
| heck | 0.5.0 | MIT OR Apache-2.0 | build or runtime |
| hex | 0.4.3 | MIT OR Apache-2.0 | build or runtime |
| hkdf | 0.12.4 | MIT OR Apache-2.0 | build or runtime |
| hmac | 0.12.1 | MIT OR Apache-2.0 | build or runtime |
| home | 0.5.12 | MIT OR Apache-2.0 | build or runtime |
| http | 1.4.1 | MIT OR Apache-2.0 | build or runtime |
| http-body | 1.0.1 | MIT | build or runtime |
| http-body-util | 0.1.3 | MIT | build or runtime |
| httparse | 1.10.1 | MIT OR Apache-2.0 | build or runtime |
| httpdate | 1.0.3 | MIT OR Apache-2.0 | build or runtime |
| hyper | 1.10.1 | MIT | build or runtime |
| hyper-rustls | 0.27.9 | Apache-2.0 OR ISC OR MIT | build or runtime |
| hyper-util | 0.1.20 | MIT | build or runtime |
| icu_collections | 2.2.0 | Unicode-3.0 | build or runtime |
| icu_locale_core | 2.2.0 | Unicode-3.0 | build or runtime |
| icu_normalizer | 2.2.0 | Unicode-3.0 | build or runtime |
| icu_normalizer_data | 2.2.0 | Unicode-3.0 | build or runtime |
| icu_properties | 2.2.0 | Unicode-3.0 | build or runtime |
| icu_properties_data | 2.2.0 | Unicode-3.0 | build or runtime |
| icu_provider | 2.2.0 | Unicode-3.0 | build or runtime |
| id-arena | 2.3.0 | MIT/Apache-2.0 | build or runtime |
| idna | 1.1.0 | MIT OR Apache-2.0 | build or runtime |
| idna_adapter | 1.2.2 | Apache-2.0 OR MIT | build or runtime |
| indexmap | 2.14.0 | Apache-2.0 OR MIT | build or runtime |
| inout | 0.1.4 | MIT OR Apache-2.0 | build or runtime |
| ipnet | 2.12.0 | MIT OR Apache-2.0 | build or runtime |
| itoa | 1.0.18 | MIT OR Apache-2.0 | build or runtime |
| js-sys | 0.3.99 | MIT OR Apache-2.0 | build or runtime |
| lazy_static | 1.5.0 | MIT OR Apache-2.0 | build or runtime |
| leb128fmt | 0.1.0 | MIT OR Apache-2.0 | build or runtime |
| libc | 0.2.186 | MIT OR Apache-2.0 | build or runtime |
| libm | 0.2.16 | MIT | build or runtime |
| libredox | 0.1.17 | MIT | build or runtime |
| libsqlite3-sys | 0.30.1 | MIT | build or runtime |
| linux-raw-sys | 0.12.1 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | build or runtime |
| litemap | 0.8.2 | Unicode-3.0 | build or runtime |
| lock_api | 0.4.14 | MIT OR Apache-2.0 | build or runtime |
| log | 0.4.30 | MIT OR Apache-2.0 | build or runtime |
| lru-slab | 0.1.2 | MIT OR Apache-2.0 OR Zlib | build or runtime |
| matchers | 0.2.0 | MIT | build or runtime |
| matchit | 0.8.4 | MIT AND BSD-3-Clause | build or runtime |
| md-5 | 0.10.6 | MIT OR Apache-2.0 | build or runtime |
| memchr | 2.8.1 | Unlicense OR MIT | build or runtime |
| mime | 0.3.17 | MIT OR Apache-2.0 | build or runtime |
| miniz_oxide | 0.9.1 | MIT OR Zlib OR Apache-2.0 | build or runtime |
| mio | 1.2.1 | MIT | build or runtime |
| nu-ansi-term | 0.50.3 | MIT | build or runtime |
| num-bigint-dig | 0.8.6 | MIT/Apache-2.0 | build or runtime |
| num-conv | 0.2.2 | MIT OR Apache-2.0 | build or runtime |
| num-integer | 0.1.46 | MIT OR Apache-2.0 | build or runtime |
| num-iter | 0.1.45 | MIT OR Apache-2.0 | build or runtime |
| num-traits | 0.2.19 | MIT OR Apache-2.0 | build or runtime |
| once_cell | 1.21.4 | MIT OR Apache-2.0 | build or runtime |
| opaque-debug | 0.3.1 | MIT OR Apache-2.0 | build or runtime |
| parking | 2.2.1 | Apache-2.0 OR MIT | build or runtime |
| parking_lot | 0.12.5 | MIT OR Apache-2.0 | build or runtime |
| parking_lot_core | 0.9.12 | MIT OR Apache-2.0 | build or runtime |
| password-hash | 0.5.0 | MIT OR Apache-2.0 | build or runtime |
| pem-rfc7468 | 0.7.0 | Apache-2.0 OR MIT | build or runtime |
| percent-encoding | 2.3.2 | MIT OR Apache-2.0 | build or runtime |
| pin-project-lite | 0.2.17 | Apache-2.0 OR MIT | build or runtime |
| pkcs1 | 0.7.5 | Apache-2.0 OR MIT | build or runtime |
| pkcs8 | 0.10.2 | Apache-2.0 OR MIT | build or runtime |
| pkg-config | 0.3.33 | MIT OR Apache-2.0 | build or runtime |
| plain | 0.2.3 | MIT/Apache-2.0 | build or runtime |
| poly1305 | 0.8.0 | Apache-2.0 OR MIT | build or runtime |
| potential_utf | 0.1.5 | Unicode-3.0 | build or runtime |
| powerfmt | 0.2.0 | MIT OR Apache-2.0 | build or runtime |
| ppv-lite86 | 0.2.21 | MIT OR Apache-2.0 | build or runtime |
| prettyplease | 0.2.37 | MIT OR Apache-2.0 | build or runtime |
| proc-macro2 | 1.0.106 | MIT OR Apache-2.0 | build or runtime |
| quinn | 0.11.9 | MIT OR Apache-2.0 | build or runtime |
| quinn-proto | 0.11.19 | MIT OR Apache-2.0 | build or runtime |
| quinn-udp | 0.5.14 | MIT OR Apache-2.0 | build or runtime |
| quote | 1.0.45 | MIT OR Apache-2.0 | build or runtime |
| r-efi | 5.3.0 | MIT OR Apache-2.0 OR LGPL-2.1-or-later | build or runtime |
| r-efi | 6.0.0 | MIT OR Apache-2.0 OR LGPL-2.1-or-later | build or runtime |
| rand | 0.10.5 | MIT OR Apache-2.0 | build or runtime |
| rand | 0.8.6 | MIT OR Apache-2.0 | build or runtime |
| rand | 0.9.4 | MIT OR Apache-2.0 | build or runtime |
| rand_chacha | 0.3.1 | MIT OR Apache-2.0 | build or runtime |
| rand_chacha | 0.9.0 | MIT OR Apache-2.0 | build or runtime |
| rand_core | 0.10.1 | MIT OR Apache-2.0 | build or runtime |
| rand_core | 0.6.4 | MIT OR Apache-2.0 | build or runtime |
| rand_core | 0.9.5 | MIT OR Apache-2.0 | build or runtime |
| rand_pcg | 0.10.3 | MIT OR Apache-2.0 | build or runtime |
| redox_syscall | 0.5.18 | MIT | build or runtime |
| redox_syscall | 0.8.0 | MIT | build or runtime |
| regex | 1.13.1 | MIT OR Apache-2.0 | build or runtime |
| regex-automata | 0.4.18 | MIT OR Apache-2.0 | build or runtime |
| regex-syntax | 0.8.11 | MIT OR Apache-2.0 | build or runtime |
| reqwest | 0.12.28 | MIT OR Apache-2.0 | build or runtime |
| ring | 0.17.14 | Apache-2.0 AND ISC | build or runtime |
| roxmltree | 0.21.1 | MIT OR Apache-2.0 | build or runtime |
| rsa | 0.9.10 | MIT OR Apache-2.0 | build or runtime |
| rustc-hash | 2.1.2 | Apache-2.0 OR MIT | build or runtime |
| rustix | 1.1.5 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | build or runtime |
| rustls | 0.23.47 | Apache-2.0 OR ISC OR MIT | build or runtime |
| rustls-pki-types | 1.14.1 | MIT OR Apache-2.0 | build or runtime |
| rustls-webpki | 0.103.15 | ISC | build or runtime |
| rustversion | 1.0.22 | MIT OR Apache-2.0 | build or runtime |
| ryu | 1.0.23 | Apache-2.0 OR BSL-1.0 | build or runtime |
| scopeguard | 1.2.0 | MIT OR Apache-2.0 | build or runtime |
| semver | 1.0.28 | MIT OR Apache-2.0 | build or runtime |
| serde | 1.0.228 | MIT OR Apache-2.0 | build or runtime |
| serde_core | 1.0.228 | MIT OR Apache-2.0 | build or runtime |
| serde_derive | 1.0.228 | MIT OR Apache-2.0 | build or runtime |
| serde_json | 1.0.150 | MIT OR Apache-2.0 | build or runtime |
| serde_path_to_error | 0.1.20 | MIT OR Apache-2.0 | build or runtime |
| serde_urlencoded | 0.7.1 | MIT/Apache-2.0 | build or runtime |
| sha1 | 0.10.6 | MIT OR Apache-2.0 | build or runtime |
| sha2 | 0.10.9 | MIT OR Apache-2.0 | build or runtime |
| sharded-slab | 0.1.7 | MIT | build or runtime |
| shlex | 2.0.1 | MIT OR Apache-2.0 | build or runtime |
| signal-hook-registry | 1.4.8 | MIT OR Apache-2.0 | build or runtime |
| signature | 2.2.0 | Apache-2.0 OR MIT | build or runtime |
| simd-adler32 | 0.3.10 | MIT | build or runtime |
| slab | 0.4.12 | MIT | build or runtime |
| smallvec | 1.15.1 | MIT OR Apache-2.0 | build or runtime |
| socket2 | 0.6.4 | MIT OR Apache-2.0 | build or runtime |
| spin | 0.9.8 | MIT | build or runtime |
| spki | 0.7.3 | Apache-2.0 OR MIT | build or runtime |
| sqlx | 0.8.6 | MIT OR Apache-2.0 | build or runtime |
| sqlx-core | 0.8.6 | MIT OR Apache-2.0 | build or runtime |
| sqlx-macros | 0.8.6 | MIT OR Apache-2.0 | build or runtime |
| sqlx-macros-core | 0.8.6 | MIT OR Apache-2.0 | build or runtime |
| sqlx-mysql | 0.8.6 | MIT OR Apache-2.0 | build or runtime |
| sqlx-postgres | 0.8.6 | MIT OR Apache-2.0 | build or runtime |
| sqlx-sqlite | 0.8.6 | MIT OR Apache-2.0 | build or runtime |
| stable_deref_trait | 1.2.1 | MIT OR Apache-2.0 | build or runtime |
| stringprep | 0.1.5 | MIT/Apache-2.0 | build or runtime |
| subtle | 2.6.1 | BSD-3-Clause | build or runtime |
| syn | 2.0.117 | MIT OR Apache-2.0 | build or runtime |
| sync_wrapper | 1.0.2 | Apache-2.0 | build or runtime |
| synstructure | 0.13.2 | MIT | build or runtime |
| tar | 0.4.46 | MIT OR Apache-2.0 | build or runtime |
| thiserror | 1.0.69 | MIT OR Apache-2.0 | build or runtime |
| thiserror | 2.0.18 | MIT OR Apache-2.0 | build or runtime |
| thiserror-impl | 1.0.69 | MIT OR Apache-2.0 | build or runtime |
| thiserror-impl | 2.0.18 | MIT OR Apache-2.0 | build or runtime |
| thread_local | 1.1.9 | MIT OR Apache-2.0 | build or runtime |
| time | 0.3.47 | MIT OR Apache-2.0 | build or runtime |
| time-core | 0.1.8 | MIT OR Apache-2.0 | build or runtime |
| time-macros | 0.2.27 | MIT OR Apache-2.0 | build or runtime |
| tinystr | 0.8.3 | Unicode-3.0 | build or runtime |
| tinyvec | 1.11.0 | Zlib OR Apache-2.0 OR MIT | build or runtime |
| tinyvec_macros | 0.1.1 | MIT OR Apache-2.0 OR Zlib | build or runtime |
| tokio | 1.52.3 | MIT | build or runtime |
| tokio-macros | 2.7.0 | MIT | build or runtime |
| tokio-rustls | 0.26.4 | MIT OR Apache-2.0 | build or runtime |
| tokio-stream | 0.1.18 | MIT | build or runtime |
| tokio-tungstenite | 0.29.0 | MIT | build or runtime |
| tokio-util | 0.7.20 | MIT | build or runtime |
| tower | 0.5.3 | MIT | build or runtime |
| tower-http | 0.6.11 | MIT | build or runtime |
| tower-layer | 0.3.3 | MIT | build or runtime |
| tower-service | 0.3.3 | MIT | build or runtime |
| tracing | 0.1.44 | MIT | build or runtime |
| tracing-attributes | 0.1.31 | MIT | build or runtime |
| tracing-core | 0.1.36 | MIT | build or runtime |
| tracing-log | 0.2.0 | MIT | build or runtime |
| tracing-subscriber | 0.3.23 | MIT | build or runtime |
| try-lock | 0.2.5 | MIT | build or runtime |
| tungstenite | 0.29.0 | MIT OR Apache-2.0 | build or runtime |
| typenum | 1.20.1 | MIT OR Apache-2.0 | build or runtime |
| unicode-bidi | 0.3.18 | MIT OR Apache-2.0 | build or runtime |
| unicode-ident | 1.0.24 | (MIT OR Apache-2.0) AND Unicode-3.0 | build or runtime |
| unicode-normalization | 0.1.25 | MIT OR Apache-2.0 | build or runtime |
| unicode-properties | 0.1.4 | MIT/Apache-2.0 | build or runtime |
| unicode-xid | 0.2.6 | MIT OR Apache-2.0 | build or runtime |
| universal-hash | 0.5.1 | MIT OR Apache-2.0 | build or runtime |
| untrusted | 0.9.0 | ISC | build or runtime |
| url | 2.5.8 | MIT OR Apache-2.0 | build or runtime |
| utf8_iter | 1.0.4 | Apache-2.0 OR MIT | build or runtime |
| uuid | 1.23.2 | Apache-2.0 OR MIT | build or runtime |
| valuable | 0.1.1 | MIT | build or runtime |
| vcpkg | 0.2.15 | MIT/Apache-2.0 | build or runtime |
| version_check | 0.9.5 | MIT/Apache-2.0 | build or runtime |
| want | 0.3.1 | MIT | build or runtime |
| wasi | 0.11.1+wasi-snapshot-preview1 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | build or runtime |
| wasip2 | 1.0.3+wasi-0.2.9 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | build or runtime |
| wasip3 | 0.4.0+wasi-0.3.0-rc-2026-01-06 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | build or runtime |
| wasite | 0.1.0 | Apache-2.0 OR BSL-1.0 OR MIT | build or runtime |
| wasm-bindgen | 0.2.122 | MIT OR Apache-2.0 | build or runtime |
| wasm-bindgen-futures | 0.4.72 | MIT OR Apache-2.0 | build or runtime |
| wasm-bindgen-macro | 0.2.122 | MIT OR Apache-2.0 | build or runtime |
| wasm-bindgen-macro-support | 0.2.122 | MIT OR Apache-2.0 | build or runtime |
| wasm-bindgen-shared | 0.2.122 | MIT OR Apache-2.0 | build or runtime |
| wasm-encoder | 0.244.0 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | build or runtime |
| wasm-metadata | 0.244.0 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | build or runtime |
| wasm-streams | 0.4.2 | MIT OR Apache-2.0 | build or runtime |
| wasmparser | 0.244.0 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | build or runtime |
| web-sys | 0.3.99 | MIT OR Apache-2.0 | build or runtime |
| web-time | 1.1.0 | MIT OR Apache-2.0 | build or runtime |
| webpki-roots | 0.26.11 | CDLA-Permissive-2.0 | build or runtime |
| webpki-roots | 1.0.7 | CDLA-Permissive-2.0 | build or runtime |
| whoami | 1.6.1 | Apache-2.0 OR BSL-1.0 OR MIT | build or runtime |
| windows-link | 0.2.1 | MIT OR Apache-2.0 | build or runtime |
| windows-sys | 0.48.0 | MIT OR Apache-2.0 | build or runtime |
| windows-sys | 0.52.0 | MIT OR Apache-2.0 | build or runtime |
| windows-sys | 0.60.2 | MIT OR Apache-2.0 | build or runtime |
| windows-sys | 0.61.2 | MIT OR Apache-2.0 | build or runtime |
| windows-targets | 0.48.5 | MIT OR Apache-2.0 | build or runtime |
| windows-targets | 0.52.6 | MIT OR Apache-2.0 | build or runtime |
| windows-targets | 0.53.5 | MIT OR Apache-2.0 | build or runtime |
| windows_aarch64_gnullvm | 0.48.5 | MIT OR Apache-2.0 | build or runtime |
| windows_aarch64_gnullvm | 0.52.6 | MIT OR Apache-2.0 | build or runtime |
| windows_aarch64_gnullvm | 0.53.1 | MIT OR Apache-2.0 | build or runtime |
| windows_aarch64_msvc | 0.48.5 | MIT OR Apache-2.0 | build or runtime |
| windows_aarch64_msvc | 0.52.6 | MIT OR Apache-2.0 | build or runtime |
| windows_aarch64_msvc | 0.53.1 | MIT OR Apache-2.0 | build or runtime |
| windows_i686_gnu | 0.48.5 | MIT OR Apache-2.0 | build or runtime |
| windows_i686_gnu | 0.52.6 | MIT OR Apache-2.0 | build or runtime |
| windows_i686_gnu | 0.53.1 | MIT OR Apache-2.0 | build or runtime |
| windows_i686_gnullvm | 0.52.6 | MIT OR Apache-2.0 | build or runtime |
| windows_i686_gnullvm | 0.53.1 | MIT OR Apache-2.0 | build or runtime |
| windows_i686_msvc | 0.48.5 | MIT OR Apache-2.0 | build or runtime |
| windows_i686_msvc | 0.52.6 | MIT OR Apache-2.0 | build or runtime |
| windows_i686_msvc | 0.53.1 | MIT OR Apache-2.0 | build or runtime |
| windows_x86_64_gnu | 0.48.5 | MIT OR Apache-2.0 | build or runtime |
| windows_x86_64_gnu | 0.52.6 | MIT OR Apache-2.0 | build or runtime |
| windows_x86_64_gnu | 0.53.1 | MIT OR Apache-2.0 | build or runtime |
| windows_x86_64_gnullvm | 0.48.5 | MIT OR Apache-2.0 | build or runtime |
| windows_x86_64_gnullvm | 0.52.6 | MIT OR Apache-2.0 | build or runtime |
| windows_x86_64_gnullvm | 0.53.1 | MIT OR Apache-2.0 | build or runtime |
| windows_x86_64_msvc | 0.48.5 | MIT OR Apache-2.0 | build or runtime |
| windows_x86_64_msvc | 0.52.6 | MIT OR Apache-2.0 | build or runtime |
| windows_x86_64_msvc | 0.53.1 | MIT OR Apache-2.0 | build or runtime |
| wit-bindgen | 0.51.0 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | build or runtime |
| wit-bindgen | 0.57.1 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | build or runtime |
| wit-bindgen-core | 0.51.0 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | build or runtime |
| wit-bindgen-rust | 0.51.0 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | build or runtime |
| wit-bindgen-rust-macro | 0.51.0 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | build or runtime |
| wit-component | 0.244.0 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | build or runtime |
| wit-parser | 0.244.0 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | build or runtime |
| writeable | 0.6.3 | Unicode-3.0 | build or runtime |
| xattr | 1.6.1 | MIT OR Apache-2.0 | build or runtime |
| yoke | 0.8.2 | Unicode-3.0 | build or runtime |
| yoke-derive | 0.8.2 | Unicode-3.0 | build or runtime |
| zerocopy | 0.8.50 | BSD-2-Clause OR Apache-2.0 OR MIT | build or runtime |
| zerocopy-derive | 0.8.50 | BSD-2-Clause OR Apache-2.0 OR MIT | build or runtime |
| zerofrom | 0.1.8 | Unicode-3.0 | build or runtime |
| zerofrom-derive | 0.1.7 | Unicode-3.0 | build or runtime |
| zeroize | 1.8.2 | Apache-2.0 OR MIT | build or runtime |
| zerotrie | 0.2.4 | Unicode-3.0 | build or runtime |
| zerovec | 0.11.6 | Unicode-3.0 | build or runtime |
| zerovec-derive | 0.11.3 | Unicode-3.0 | build or runtime |
| zlib-rs | 0.6.8 | Zlib | build or runtime |
| zmij | 1.0.21 | MIT | build or runtime |

## Settings site packages (152)

| Package | Version | License | Use |
| --- | --- | --- | --- |
| @asamuzakjp/css-color | 7.1.4 | MIT | build only |
| @asamuzakjp/dom-selector | 9.2.4 | MIT | build only |
| @babel/code-frame | 7.29.7 | MIT | build only |
| @babel/helper-validator-identifier | 7.29.7 | MIT | build only |
| @babel/runtime | 7.29.10 | MIT | build only |
| @bramus/specificity | 2.4.3 | MIT | build only |
| @csstools/color-helpers | 6.1.2 | MIT-0 | build only |
| @csstools/css-calc | 3.4.3 | MIT | build only |
| @csstools/css-color-parser | 4.2.6 | MIT | build only |
| @csstools/css-parser-algorithms | 4.0.2 | MIT | build only |
| @csstools/css-syntax-patches-for-csstree | 1.1.15 | MIT-0 | build only |
| @csstools/css-tokenizer | 4.0.2 | MIT | build only |
| @emnapi/core | 2.0.0-beta.2 | MIT | build only |
| @emnapi/runtime | 2.0.0-beta.2 | MIT | build only |
| @emnapi/wasi-threads | 2.2.0 | MIT | build only |
| @exodus/bytes | 1.16.0 | MIT | build only |
| @fontsource-variable/inter | 5.3.0 | OFL-1.1 | shipped |
| @jridgewell/sourcemap-codec | 1.6.0 | MIT | build only |
| @napi-rs/wasm-runtime | 1.2.6 | MIT | build only |
| @oxc-project/types | 0.156.0 | MIT | build only |
| @rolldown/binding-android-arm-eabi | 1.2.19 | MIT | build only |
| @rolldown/binding-android-arm64 | 1.2.19 | MIT | build only |
| @rolldown/binding-darwin-arm64 | 1.2.19 | MIT | build only |
| @rolldown/binding-darwin-x64 | 1.2.19 | MIT | build only |
| @rolldown/binding-freebsd-x64 | 1.2.19 | MIT | build only |
| @rolldown/binding-linux-arm-gnueabihf | 1.2.19 | MIT | build only |
| @rolldown/binding-linux-arm64-gnu | 1.2.19 | MIT | build only |
| @rolldown/binding-linux-arm64-musl | 1.2.19 | MIT | build only |
| @rolldown/binding-linux-ppc64-gnu | 1.2.19 | MIT | build only |
| @rolldown/binding-linux-s390x-gnu | 1.2.19 | MIT | build only |
| @rolldown/binding-linux-x64-gnu | 1.2.19 | MIT | build only |
| @rolldown/binding-linux-x64-musl | 1.2.19 | MIT | build only |
| @rolldown/binding-openharmony-arm64 | 1.2.19 | MIT | build only |
| @rolldown/binding-wasm32-wasi | 1.2.19 | MIT | build only |
| @rolldown/binding-win32-arm64-msvc | 1.2.19 | MIT | build only |
| @rolldown/binding-win32-x64-msvc | 1.2.19 | MIT | build only |
| @rolldown/pluginutils | 1.0.1 | MIT | build only |
| @standard-schema/spec | 1.1.0 | MIT | build only |
| @testing-library/dom | 10.4.2 | MIT | build only |
| @testing-library/react | 16.3.3 | MIT | build only |
| @tybys/wasm-util | 0.10.5 | MIT | build only |
| @types/aria-query | 5.0.4 | MIT | build only |
| @types/chai | 5.2.3 | MIT | build only |
| @types/d3-force | 3.0.10 | MIT | build only |
| @types/deep-eql | 4.0.2 | MIT | build only |
| @types/estree | 1.0.11 | MIT | build only |
| @types/node | 24.10.1 | MIT | build only |
| @types/react | 19.2.14 | MIT | build only |
| @types/react-dom | 19.2.3 | MIT | build only |
| @vitejs/plugin-react | 6.1.1 | MIT | build only |
| @vitest/expect | 4.1.12 | MIT | build only |
| @vitest/mocker | 4.1.12 | MIT | build only |
| @vitest/pretty-format | 4.1.12 | MIT | build only |
| @vitest/runner | 4.1.12 | MIT | build only |
| @vitest/snapshot | 4.1.12 | MIT | build only |
| @vitest/spy | 4.1.12 | MIT | build only |
| @vitest/utils | 4.1.12 | MIT | build only |
| ansi-regex | 5.0.1 | MIT | build only |
| ansi-styles | 5.2.0 | MIT | build only |
| aria-query | 5.3.0 | Apache-2.0 | build only |
| assertion-error | 2.0.1 | MIT | build only |
| bidi-js | 1.1.0 | MIT | build only |
| chai | 6.3.0 | MIT | build only |
| convert-source-map | 2.0.0 | MIT | build only |
| css-tree | 3.2.1 | MIT | build only |
| csstype | 3.2.3 | MIT | build only |
| d3-dispatch | 3.0.1 | ISC | shipped |
| d3-force | 3.0.0 | ISC | shipped |
| d3-quadtree | 3.0.1 | ISC | shipped |
| d3-timer | 3.0.1 | ISC | shipped |
| data-urls | 8.0.0 | MIT | build only |
| decimal.js | 10.6.0 | MIT | build only |
| dequal | 2.0.3 | MIT | build only |
| detect-libc | 2.1.2 | Apache-2.0 | build only |
| dom-accessibility-api | 0.5.16 | MIT | build only |
| entities | 9.0.0 | BSD-2-Clause | build only |
| es-module-lexer | 2.3.2 | MIT | build only |
| estree-walker | 3.0.3 | MIT | build only |
| events | 3.3.0 | MIT | shipped |
| expect-type | 1.4.0 | Apache-2.0 | build only |
| fdir | 6.5.0 | MIT | build only |
| fsevents | 2.3.3 | MIT | build only |
| graphology | 0.26.0 | MIT | shipped |
| graphology-communities-louvain | 2.0.2 | MIT | shipped |
| graphology-indices | 0.17.0 | MIT | shipped |
| graphology-types | 0.24.8 | MIT | shipped |
| graphology-utils | 2.5.2 | MIT | shipped |
| html-encoding-sniffer | 7.0.0 | MIT | build only |
| is-potential-custom-element-name | 1.0.1 | MIT | build only |
| js-tokens | 4.0.0 | MIT | build only |
| jsdom | 30.1.2 | MIT | build only |
| lightningcss | 1.33.0 | MPL-2.0 | build only |
| lightningcss-android-arm64 | 1.33.0 | MPL-2.0 | build only |
| lightningcss-darwin-arm64 | 1.33.0 | MPL-2.0 | build only |
| lightningcss-darwin-x64 | 1.33.0 | MPL-2.0 | build only |
| lightningcss-freebsd-x64 | 1.33.0 | MPL-2.0 | build only |
| lightningcss-linux-arm-gnueabihf | 1.33.0 | MPL-2.0 | build only |
| lightningcss-linux-arm64-gnu | 1.33.0 | MPL-2.0 | build only |
| lightningcss-linux-arm64-musl | 1.33.0 | MPL-2.0 | build only |
| lightningcss-linux-x64-gnu | 1.33.0 | MPL-2.0 | build only |
| lightningcss-linux-x64-musl | 1.33.0 | MPL-2.0 | build only |
| lightningcss-win32-arm64-msvc | 1.33.0 | MPL-2.0 | build only |
| lightningcss-win32-x64-msvc | 1.33.0 | MPL-2.0 | build only |
| lru-cache | 11.5.3 | BlueOak-1.0.0 | build only |
| lz-string | 1.5.0 | MIT | build only |
| magic-string | 0.30.21 | MIT | build only |
| mdn-data | 2.27.1 | CC0-1.0 | build only |
| mnemonist | 0.39.8 | MIT | shipped |
| nanoid | 3.3.20 | MIT | build only |
| obliterator | 2.0.5 | MIT | shipped |
| obug | 2.2.1 | MIT | build only |
| pandemonium | 2.4.1 | MIT | shipped |
| parse5 | 8.1.1 | MIT | build only |
| pathe | 2.0.3 | MIT | build only |
| picocolors | 1.1.1 | ISC | build only |
| picomatch | 4.0.7 | MIT | build only |
| playwright-core | 1.58.2 | Apache-2.0 | build only |
| postcss | 8.5.29 | MIT | build only |
| pretty-format | 27.5.1 | MIT | build only |
| punycode | 2.3.1 | MIT | build only |
| react | 19.2.8 | MIT | shipped |
| react-dom | 19.2.8 | MIT | shipped |
| react-is | 17.0.2 | MIT | build only |
| require-from-string | 2.0.2 | MIT | build only |
| rolldown | 1.2.19 | MIT | build only |
| saxes | 6.0.0 | ISC | build only |
| scheduler | 0.27.0 | MIT | shipped |
| siginfo | 2.0.0 | ISC | build only |
| source-map-js | 1.2.2 | BSD-3-Clause | build only |
| stackback | 0.0.2 | MIT | build only |
| std-env | 4.3.0 | MIT | build only |
| tinybench | 2.9.0 | MIT | build only |
| tinyexec | 1.3.1 | MIT | build only |
| tinyglobby | 0.2.17 | MIT | build only |
| tinyrainbow | 3.2.1 | MIT | build only |
| tldts | 7.4.18 | MIT | build only |
| tldts-core | 7.4.18 | MIT | build only |
| tough-cookie | 6.0.2 | BSD-3-Clause | build only |
| tr46 | 7.0.0 | MIT | build only |
| tslib | 2.9.1 | 0BSD | build only |
| typescript | 6.0.3 | Apache-2.0 | build only |
| undici | 8.14.1 | MIT | build only |
| undici-types | 7.16.0 | MIT | build only |
| vite | 8.2.6 | MIT | build only |
| vitest | 4.1.12 | MIT | build only |
| w3c-xmlserializer | 6.0.0 | MIT | build only |
| webidl-conversions | 8.0.1 | BSD-2-Clause | build only |
| whatwg-mimetype | 5.0.0 | MIT | build only |
| whatwg-url | 17.2.0 | MIT | build only |
| why-is-node-running | 2.3.0 | MIT | build only |
| xml-name-validator | 5.0.0 | Apache-2.0 | build only |
| xmlchars | 2.2.0 | MIT | build only |
