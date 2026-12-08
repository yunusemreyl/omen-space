# OMEN Space CLI (`omen-cli`)

`omen-cli` provides a fast, unprivileged terminal CLI and interactive dashboard backed by `omen-space-daemon` over D-Bus.

## Common Usage Examples

```bash
# Inspect live telemetry, profiles, battery limit, and MUX status
omen-cli system info

# Network telemetry, Network Booster controls & settings backup/restore
omen-cli system network
omen-cli system lag-reduction on
omen-cli system game-priority on
omen-cli system apps
omen-cli system app-limit firefox 50000 10000
omen-cli system dual-force on
omen-cli system export-settings ~/omen-backup.json
omen-cli system import-settings ~/omen-backup.json

# Launch an unprivileged game wrapped for Game Priority & app profiles
omen-cli game-run %command%

# Check upstream updates
omen-cli system check-update

# Switch performance profile (power-saver | balanced | performance), power sync, or GameMode
omen-cli power set-profile performance
omen-cli power system-sync on
omen-cli power gamemode on

# Set BIOS GPU MUX mode (hardware-supported modes only: hybrid | discrete | advanced | integrated)
omen-cli power set-mux hybrid

# Fan mode or manual speed percentage
omen-cli fan auto
omen-cli fan max
omen-cli fan 75

# Keyboard lighting
omen-cli rgb static FF0033

# Toggle Quick HUD overlay
omen-cli overlay toggle

# Interactive TUI dashboard
omen-cli
```
