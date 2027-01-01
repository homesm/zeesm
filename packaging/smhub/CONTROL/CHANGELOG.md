## v0.9.0-1~beta1
_not released yet_

* The first beta of zeesm, numbered 0.9.0.

## v0.1.0-3
_released on 20261107, development channel_

* Built from source for the development feed: the same `full`
  build with plain HTTP on port 8787 and the web UI, linked against the hub's own C
  library.
* The configuration folder and file are private to the service's account (`0700` and
  `0600`) after every install and upgrade, as the daemon writes them. A failed step
  stops the installation before the service starts.

## v0.1.0-2
_Packaged on 20261106_

* Serve the web UI over plain HTTP on port 8787, so it opens from the hub's web interface
  however that was opened. A first install gets this; an existing configuration keeps
  its `[api]` settings.

## v0.1.0-1
_Packaged on 20261106_

* First SMHUB package of zeesm 0.1.0: the `full` build with the web UI.
* Adds the hub's first Zigbee radio (`/dev/ttyS1`) as a coordinator on first install.
