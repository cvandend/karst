# Karst

Karst host without a screen. Paired devices reach Home Assistant and other HTTP or HTTPS
services on this network from the Karst app, through this machine. Nothing is exposed to the
internet: the add-on connects out to a Karst Relay and, per device, over WebRTC.

## Configuration

| Option | |
| --- | --- |
| `relay` | Karst Relay address, `wss://…`. A relay key goes after `#` |
| `name` | Name shown in the app |
| `services` | List of `name` and `url` (`http://`, `https://`, `ssh://[user@]host[:22]`, `tcp://host:port`). Resolved and connected from this machine |

Restart the add-on after a change. Default service: `http://127.0.0.1:8123`. With TLS on
Home Assistant, use the name the certificate is for, such as `https://ha.example.org:8123`.

## Pairing

Open the web UI, press "Pair device" and scan the code with the Karst app ("Add a computer").
The code works once, for 15 minutes. The same page lists and removes paired devices.

## Notes

- Host network: direct connections on the LAN, and Wake-on-LAN for other Karst hosts.
- State (key, paired devices) is in `/data/karst` and part of the add-on backup.
- The pairing page listens on `172.30.32.1:47823` and answers ingress only.
