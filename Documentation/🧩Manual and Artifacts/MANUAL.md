# CAPTURE.Recorder — manual

← [Wiki home](../README.md)

## Purpose

The recorder keeps the measurements of the bench. It stores each reading per device, with its time. It also asks each instrument for its settings and readings. No panel must be open. The container name is `Agent-CAPTURE_RECORDER`.

It is a data recorder. It does not keep the logs of the application.

## Before you start

- You need Docker.
- You need the MQTT broker of the portal.
- You need the instrument library at `PODS/POD.THICK/INSTRUMENTS`.
- You need the volume `apkaudio_os-captures`.

## Start the recorder

1. Go to the root of the APK.audio repository.
2. Start the stack:

```bash
PODS/POD.manager/MANAGER.Docktor/K8/up-stack.sh CAPTURE.Recorder
```

The portal broker file also includes this stack.

## Record and stop

CAUTION: While the recorder records, it sends commands to instruments. The round robin changes the measurement function of a meter on its front panel.

The recorder starts stopped. It does not send its own commands until you push RECORD.

1. Push the RECORD button on the OS taskbar.
2. To stop, push STOP.

The button writes `1` or `0`, retained, to `APK.audio/System/Protocols/capture-recorder/incoming/record`.

## Controls for one device

The Capture Timeline has these controls beside the name of a track.

| Control | Effect |
|---|---|
| Record-arm | The recorder asks this unit on its schedule. It asks other units only when the bench is idle |
| F (focus) | The recorder asks this unit more often. The height of the track sets the rate |
| K (kill) | The recorder asks this unit nothing and keeps nothing from it |
| Mute | The recorder keeps a repeating value only when it changes, plus one row each hour |

## Read the data

The recorder writes one SQLite file, `/data/captures/captures.sqlite`. WEB.OsApi reads it for the OS Recording page. The picture shows its tables.

![SQL of the recorder database: reads, rigs, attention, screens, blobs, nab_known, agent, selftests, sessions and muted](../📸Shots/database-schema.png)

## Change the settings

All settings are in `SRC/config.ini`, section `[captures]`. An environment variable `APKOS_CAPTURES_<KEY>` replaces a setting.

![Setting names and values of the captures section](../📸Shots/tunables.png)

1. Change the value in `SRC/config.ini`.
2. Build and start the container again.

## Check that it runs

1. Run `docker inspect` on the container, or look at its health state.
2. The healthcheck runs `apkaudio-capture-recorder --health` each 30 seconds.

## Troubleshooting

| Problem | Cause | Action |
|---|---|---|
| No rows are added | RECORD is stopped, or the units are not proven alive | Push RECORD. Check the `offline` list in the status |
| `no database ... broadcasting only` | The recorder cannot open the file | Check the owner of the volume. The user is `10001:999` |
| `no instrument library: nothing is asked` | The library folder is absent | Check the bind of `INSTRUMENTS` to `/library` |
| A unit is never asked | The unit is killed, or it is offline | Release K. Check the unit |
| `messages dropped: the request queue is full` | The broker does not accept messages fast enough | Check the broker |
| A setting does not update | The value is settled and left the stack | Set any value on the unit. The recorder asks again |

## Limits

- The recorder sends one command at a time to each unit.
- It keeps reads for 2 days and other rows for 7 days.
- It does not prune sessions, self-tests or mutes.
- Screen capture is off by default.
- It opens no port.
