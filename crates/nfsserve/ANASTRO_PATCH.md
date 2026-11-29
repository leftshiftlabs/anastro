Vendored zerofs_nfsserve 0.19.1, AGPL-3.0 (its crates.io manifest; `LICENSE` is the
BSD-3-Clause text of XetData's nfsserve, which it forks). The only source change adds an opt-in
`NFSTcpListener::with_privileged_clients` mode. DWFS requires loopback clients
from reserved ports because NFSv3 AUTH_SYS can otherwise be forged by another
unprivileged local user. Keep this check when updating the dependency.
