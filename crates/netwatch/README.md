# Netwatch

> **Vendored in Anastro:** netwatch 0.19.3 from
> [n0-computer/net-tools](https://github.com/n0-computer/net-tools), patched in through
> `[patch.crates-io]` in the workspace's `Cargo.toml`. One change, in `src/udp.rs`: a failed
> rebind marks the socket broken, so the next send or receive binds it again instead of the socket
> staying closed. The rest of this file is upstream's.

`netwatch` is a cross-platform library for monitoring of networking interfaces
and route changes.

Used in [iroh](https://github.com/n0-computer/iroh), created with love by the
[n0 team](https://n0.computer/).

# License

This project is licensed under either of

 * Apache License, Version 2.0 (http://www.apache.org/licenses/LICENSE-2.0)
 * MIT license (http://opensource.org/licenses/MIT)

at your option.

### Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this project by you, as defined in the Apache-2.0 license,
shall be dual licensed as above, without any additional terms or conditions.
