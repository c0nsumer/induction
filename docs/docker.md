# Docker

> This documentation is AI-generated. Claude, an AI tool from Anthropic, wrote it during Induction's development, directed by the project's author.

Induction is published as a container image, for amd64 and arm64:

- Docker Hub: `stevevigneau/induction`
- GitHub: `ghcr.io/c0nsumer/induction`

Both are the same image. The tag `latest` is the newest release. A version
(eg: `1.1.0`) stays as it is, so use one if you want to choose when to upgrade.

Create a folder for the database, and start the server:

```bash
mkdir data
docker run --init --user "$(id -u):$(id -g)" \
    -p 127.0.0.1:8080:8080 -v ./data:/data stevevigneau/induction
```

`--init` lets the server stop at once when the container is stopped. `--user`
runs it as you, so that it can write to the folder.

To upgrade, pull the image again (`docker pull stevevigneau/induction`), and
then stop the container and start a new one the same way. The database is in
the folder you mounted, so it stays.

Each image on GitHub has a signed record of the workflow run which built it.
To check one with the [GitHub CLI](https://cli.github.com/):

```bash
gh attestation verify oci://ghcr.io/c0nsumer/induction:1.1.0 --owner c0nsumer
```

To build the image yourself, from the `Dockerfile` in this repository:

```bash
docker build --build-arg GIT_HASH=$(git rev-parse HEAD) -t induction .
```

The build argument puts the commit in `induction --version`. Then use
`induction` in place of `stevevigneau/induction` in the commands here.

## The image

The image holds the program, the C library, CA certificates, and license
files -- no shell and no package manager. SQLite is compiled into the program.
The server runs as user 1000, not as root. The base images are pinned by
digest in the `Dockerfile`, and the program carries the list of its Rust
libraries, so an image scanner (eg: Trivy or Docker Scout) can check them.

- Database: `/data/induction.sqlite3`. Mount a folder or a named volume at
  `/data`; without one, the database lands in an anonymous volume that's easy
  to lose.
- Port: 8080. Publish it as `-p 127.0.0.1:8080:8080` to reach it from this
  computer only, or `-p 8080:8080` to open it to the network.
- Passphrase: `INDUCTION_PASSPHRASE`. The server listens on `0.0.0.0` inside
  the container, so writes through the web are off until this is set. See
  [Write access](web.md#write-access).
- Command: `serve`, with every optional part off, as when Induction is run
  without a container.

The image sets `INDUCTION_DB` and `INDUCTION_HOST`, which are the defaults of
`--db` and `--host`. So a command in the container needs neither option.

To turn on [optional parts](web.md#web-ui), give the command and its options
after the image's name. For example, the passphrase alone doesn't turn uploads
on. That needs `--upload`:

```bash
docker run --init --user "$(id -u):$(id -g)" \
    -p 127.0.0.1:8080:8080 -v ./data:/data \
    -e INDUCTION_PASSPHRASE=... stevevigneau/induction \
    serve --inspect --upload
```

With `--inspect`, anyone who can open the page can list the activities at a
point.

The same can be done with variables, which is easier in a program that manages
containers through a form (eg: Synology's Container Manager). Set any of these
to `1`, and leave the command as it is:

- `INDUCTION_INSPECT`: the same as `--inspect`.
- `INDUCTION_RENDER`: the same as `--render`.
- `INDUCTION_UPLOAD`: the same as `--upload`.
- `INDUCTION_FETCH`: the same as `--fetch`.

Unless `-v` is given, the server doesn't log individual requests, so the
container's log stays small. It still logs server errors and wrong passphrases.

Create the folder you mount before the first run, as above. If Docker creates
it, root owns it, and the server can't write to it. Without `--user`, the folder
has to be writable for user 1000.

The server needs no privileges and writes only to `/data`, so the rest can be
locked down:

```bash
docker run --init --user "$(id -u):$(id -g)" \
    --read-only --tmpfs /tmp --cap-drop ALL \
    --security-opt no-new-privileges \
    -p 127.0.0.1:8080:8080 -v ./data:/data \
    -e INDUCTION_PASSPHRASE=... stevevigneau/induction
```

The same as a Compose file (`compose.yaml`), which Synology's Container
Manager and similar programs take as a project:

```yaml
services:
  induction:
    image: stevevigneau/induction
    init: true
    user: "1000:1000"
    read_only: true
    tmpfs:
      - /tmp
    cap_drop:
      - ALL
    security_opt:
      - no-new-privileges:true
    ports:
      - "127.0.0.1:8080:8080"
    volumes:
      - ./data:/data
    environment:
      INDUCTION_PASSPHRASE: ...
    restart: unless-stopped
```

Set `user` to the owner of the `data` folder.

The other commands run the same way, eg: an import from a folder mounted
read-only:

```bash
docker run --init --rm --user "$(id -u):$(id -g)" \
    -v ./data:/data -v ~/activities:/activities:ro stevevigneau/induction \
    import /activities --progress
```

An activity's name is its path inside the container. So mount the same folder at
the same place each time. With another folder there, `--prune` removes the
activities of the first one.

Induction speaks plain HTTP. To reach it from another computer, put a proxy
which does TLS in front of it (eg: Caddy or nginx), and set a passphrase.

## Commands while the server runs

To run a command against the database of a running server, use `docker exec`, so
that it runs in the same container. Give the container a name when you start it
(`--name induction`), and then:

```bash
docker exec induction induction activities
```

The first `induction` is the container, and the second is the program.

On macOS and Windows this matters: opening the database from outside the
container while the server runs can [damage it](database.md#opening-the-file).

## Fetching activities

There are two ways to fetch into the database of a server in a container. Both
run inside the container, so both are safe while the server runs. For both, the
container needs the service's credentials. Pass them with `-e` when you start
it.

- `docker exec`: run `induction fetch` as above. This is the simpler one if
  you start fetches on the Docker host, as it needs no passphrase and no extra
  server options.
- An HTTP request: start the server with `--fetch`, and send it a request. Use
  this if the fetch is started from somewhere that can't run `docker exec` (eg:
  another computer or another container). It needs a passphrase, as the server
  listens on `0.0.0.0`.

For the second one, start the server like this:

```bash
docker run --init --name induction --user "$(id -u):$(id -g)" \
    -p 127.0.0.1:8080:8080 -v ./data:/data \
    -e INDUCTION_PASSPHRASE=... -e GARMIN_API_KEY=... stevevigneau/induction \
    serve --fetch
```

Then fetch with:

```bash
curl --fail-with-body -X POST "http://localhost:8080/fetch/garmin?lookback=30" \
    --header "Authorization: Bearer $INDUCTION_PASSPHRASE"
```

`--fail-with-body` makes `curl` end with an error if the fetch fails, so that a
scheduler can tell. To reach the server from another computer, put a proxy which
does TLS in front of it, as the passphrase is sent with the request.

To do either on a schedule, see
[Scheduled fetches](importing.md#scheduled-fetches).

## Synology

This is a setup for a Synology NAS with Container Manager (DSM 7.2): the
database in a folder which outlasts the container, a folder to put new activity
files in, and a task which imports them.

In File Station, create two folders in the `docker` shared folder, which
Container Manager made when it was installed:

- `docker/induction/data`: the database.
- `docker/induction/activities`: your activity files. Folders inside it are
  fine.

The server runs as a DSM user, and that user has to be able to write to the
`data` folder. Your own user works. A user made for it (Control Panel -> User &
Group -> Create, eg: `induction`) can do nothing else on the NAS: give it
Read-only on the `docker` shared folder, No access on the others, and no
applications. Then in File Station, open the Properties of `docker/induction`,
and under Permission give the user Read and Write, applied to the folder, its
sub-folders, and files.

To see the user's IDs, connect with SSH and run `id` with its name:

```
$ id induction
uid=1031(induction) gid=100(users) groups=100(users)
```

In Container Manager, go to Project -> Create. The project's name has to be
lower case. Choose the `docker/induction` folder as the path, choose "Create
docker-compose.yaml" as the source, and use this as the Compose file:

```yaml
services:
  induction:
    image: stevevigneau/induction
    container_name: induction
    init: true
    user: "1026:100"
    ports:
      - "8080:8080"
    volumes:
      - /volume1/docker/induction/data:/data
      - /volume1/docker/induction/activities:/activities:ro
    environment:
      INDUCTION_INSPECT: "1"
    restart: unless-stopped
```

- `user`: the `uid` and `gid` that `id` showed, as `"uid:gid"`. Use your own
  numbers, as they differ from one NAS to the next. With IDs that the `data`
  folder doesn't let write, the server can't create the database.
- `ports`: `"8080:8080"` opens the page to your network, at
  `http://<the NAS's address>:8080`. Nothing can be written through the web
  until a passphrase is set. See [Write access](web.md#write-access).
- `environment`: the optional parts to turn on, as [above](#the-image), and
  the credentials of any service you fetch from.
- `/volume1`: the volume the `docker` shared folder is on. Yours may have
  another number. The path chooser shows the folder without it
  (`/docker/induction`), but the Compose file needs the whole path.

Build the project, and the page is at the address above, with an empty map.

A container keeps the environment it was created with, so restarting it doesn't
pick up a changed variable (eg: a new passphrase or API key). Stop the project,
change the Compose file under YAML Configuration, and build it again. To move to
a new version of Induction, connect with SSH and run:

```bash
cd /volume1/docker/induction
sudo docker compose pull
sudo docker compose up -d
```

Neither touches the database, which is in the `data` folder.

To import, go to Control Panel -> Task Scheduler -> Create -> Scheduled Task ->
User-defined script. Set the user to `root`, as only root can run `docker`
there, and use this as the script:

```bash
/usr/local/bin/docker exec induction induction import /activities
```

Give it a schedule (eg: daily), or leave it disabled and start it with Run when
you've added files. An import reads only the files which are new or have
changed, so running it often costs little. The page shows the new activities by
itself.

A scheduled fetch is the same kind of task, eg:

```bash
/usr/local/bin/docker exec induction induction fetch intervals-icu
```
