---
title: Docker - One IDE
description: Work with containers, images, volumes, networks and Compose projects in the Services tool window, and run Dockerfiles and Compose files from the editor.
---

# Docker

The **Services** tool window shows your containers, images, volumes, networks and Compose projects. One IDE runs the `docker` command line tool for this, so it must be installed. One IDE never starts Docker for you.

For highlighting and completions in Dockerfiles, see [Docker language support](./languages/docker.md).

## Connect {#connect}

Open the **Services** tool window and expand **Docker**, or right-click it and choose **Connect**. Nothing runs before that. While the tool window is open, the tree follows what happens in Docker, also when you use it from a terminal.

By default, One IDE uses the daemon that the `docker` tool uses. Press **+** to add another connection:

- **Default**: `DOCKER_HOST`, or the current docker context
- **Socket**: a daemon on this computer, such as `/var/run/docker.sock`
- **TCP**: a daemon on another computer, such as `tcp://build:2376`, with the folder of `ca.pem`, `cert.pem` and `key.pem` for TLS
- **Context**: a context from `docker context ls`

Connections are stored in your [settings](./reference/all-settings.md#docker). To use a private registry, run `docker login` in a terminal. One IDE does not store registry passwords.

If Docker is not running, the tree says so. Start it, then press **Try Again**.

## Containers {#containers}

Right-click a container to start, stop, restart, pause or remove it, to open a terminal inside it, or to open a published port in the browser. Select it to see:

- **Overview**: ports, mounts, networks, limits, environment and labels
- **Log**: the last 1000 lines and everything that follows
- **Statistics**: CPU, memory, network and disk usage
- **Processes**: what runs inside
- **Inspect**: everything docker reports

Values that look like passwords, keys or tokens are hidden until you press **Show Secrets**. Logs are shown as they are.

## Images {#images}

Right-click **Images** to pull an image. Right-click an image to run a container from it, give it another name or remove it. The **Layers** tab shows how it was built.

## Compose {#compose}

Containers of a Compose project are grouped. Right-click the project for **Up**, **Start**, **Stop**, **Restart**, **Show Logs** and **Down…**. The output appears in the terminal.

**Down…** keeps the volumes. **Down with Volumes…** deletes their data.

## Dockerfiles and Compose files {#editor}

Press the run button in the gutter of a Dockerfile to build an image, or to build it and run a container. Other stages of the file have a button of their own. The image is named after the folder of the file.

In a Compose file, the button next to `services` runs all of them, and the one next to a service runs only that one.

The command palette has the same as `docker: compose up`, `docker: compose down`, `docker: build image` and `docker: run dockerfile`. They use the connection that you selected last.

## Remove things {#remove}

Whatever deletes something asks first and names what is lost. **Remove Unused…** in the menu of a group removes everything in it that no container uses.

## Limitations {#limitations}

Docker is not available in projects on another computer, in projects that others share with you, and in [Restricted Mode](./worktree-trust.md).
