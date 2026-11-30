#!/usr/bin/env bash
# Prepares a GitHub-hosted Ubuntu runner for a release image build: room on
# disk for the Nix store, swap for the link-time-optimized build, and the
# unprivileged user namespaces Nix's sandbox and systemd-repart use.
set -euo pipefail
sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0
sudo rm -rf /usr/share/dotnet /usr/local/lib/android /opt/ghc /opt/hostedtoolcache /usr/local/share/boost
sudo swapoff -a
sudo rm -f /swapfile /mnt/swapfile
swap=/swapfile
if [ -d /mnt ]; then swap=/mnt/swapfile; fi
sudo fallocate -l 16G "$swap"
sudo chmod 600 "$swap"
sudo mkswap "$swap" >/dev/null
sudo swapon "$swap"
free -h
df -h / /mnt 2>/dev/null || df -h /
