---
title: HTTP Client - One IDE
description: Write HTTP requests in .http files next to your code, send them from the editor, and read the responses.
---

# HTTP Client

Write HTTP requests in `.http` or `.rest` files, send them from the editor, and read the responses in the HTTP Client tool window. The files use the format of the JetBrains HTTP Client, so you can keep them in the repository and share them.

A request is only sent when you run it. Opening, editing or restoring a file sends nothing.

## Write a request {#write}

Choose **Run > HTTP Client > New HTTP Request**, or open any `.http` or `.rest` file.

```http
@host = localhost:8080

### Get a user
GET http://{{host}}/users/1
Accept: application/json

### Create a user
# @name createUser
POST http://{{host}}/users
Content-Type: application/json

{ "name": "Ada", "id": "{{$uuid}}" }

### Upload a file
POST http://{{host}}/import
Content-Type: application/json

< ./payload.json
```

- **Separator**: a line that starts with `###`. The text after it names the request, unless `# @name` does.
- **Comments**: lines that start with `#` or `//`, above the request line and among the headers.
- **Request line**: `METHOD URL`, or only a URL for `GET`. Indented lines that start with `?`, `&` or `/` continue the URL. `GET /path` needs a `Host` header, and a URL without a scheme gets `http://`.
- **Headers**: `Name: value` lines up to the first blank line. `Authorization: Basic user password` is sent encoded.
- **Body**: everything after the blank line. `< ./file` sends the content of a file, relative to the request file.
- **Forms**: write `a=1&b=2` with `Content-Type: application/x-www-form-urlencoded`. For `multipart/form-data`, write the boundaries yourself.

One IDE completes header names, common header values and variables. **Format Document** indents JSON bodies.

Paste a `curl` command into a request file to turn it into a request. **Convert to cURL and Copy** in the toolbar does the reverse. The copied command has the variables filled in, including secrets.

## Use variables and environments {#environments}

Write `{{name}}` in the URL, the headers or the body. Define values in the file with `@name = value`, or in environment files:

```json
{
  "$shared": { "version": "v1" },
  "dev": { "host": "localhost:8080" },
  "prod": { "host": "api.example.com" }
}
```

- `http-client.env.json` holds values to share.
- `http-client.private.env.json` holds secrets. Keep it out of version control.

One IDE uses the closest file of each kind, from the folder of the request file up to the project folder. Choose the environment above the editor, under **Run with:**. The choice is remembered for each request file, not in the project. The same menu creates the environment files.

A name in the selected environment wins over the same name in the file. In the environment, the private file wins over the public one.

A variable without a value is underlined, and the toolbar names it. A request that uses one is not sent. Go to definition on a variable opens the place that defines it.

These variables get a new value each time: `{{$uuid}}`, `{{$timestamp}}`, `{{$isoTimestamp}}`, `{{$randomInt}}`, `{{$random.uuid}}`, `{{$random.integer}}` and `{{$random.integer(from, to)}}`.

## Send requests {#run}

- Click the run button beside a request.
- Press `cmd-enter` (`ctrl-enter` on Linux and Windows) to send the request at the caret.
- Click **Run All Requests in File** in the toolbar to send all of them, in order. It stops at a request that cannot be prepared. A request that gets no response does not stop the ones after it.

Unsaved changes are included. Starting a request stops the one in progress, and **Stop** in the toolbar stops it without starting another.

Requests are only sent from projects that you trust and that are on this computer. They are not sent from remote projects, or from projects that others share with you.

### Send requests of other files {#import}

`run ./auth.http` sends all requests of another file. To send one of them by its name, import the file first:

```http
import ./auth.http

run #login (@host=localhost:8080)
```

The values in parentheses apply to this run only. The paths must stay inside the project.

## Use scripts {#scripts}

JavaScript can prepare a request and check its response:

```http
### Log in
POST http://{{host}}/login
Content-Type: application/json

{ "user": "ada" }

> {%
client.test("Logged in", () => client.assert(response.status === 200));
client.global.set("token", response.body.token);
%}

### Create an item
< {%
const signature = crypto.hmac.sha256()
  .withTextSecret(request.environment.get("key"))
  .updateWithText(request.body.tryGetSubstituted())
  .digest().toHex();
request.variables.set("signature", signature);
%}
POST http://{{host}}/items
Authorization: Bearer {{token}}
X-Signature: {{signature}}

{ "name": "Lamp" }

> ./check-item.js
```

- A script above the request line (`< {% … %}` or `< ./file.js`) runs before the request is sent. If it fails, the request is not sent.
- A script after the body (`> {% … %}` or `> ./file.js`) runs when the response is there. If it fails, you still see the response.

| Where | What scripts can use |
| --- | --- |
| Both | `client.global` (`get`, `set`, `isEmpty`, `clear`, `clearAll`), `client.log`, `client.exit` |
| Before the request | `request.variables`, `request.environment`, `request.method`, `request.url`, `request.headers`, `request.body`, `crypto` (`md5`, `sha1`, `sha256`, `sha384`, `sha512` and `hmac`) |
| After the response | `client.test`, `client.assert`, `response.status`, `response.body`, `response.headers`, `response.contentType` |

Variables in `request.variables` apply to this request only. Variables in `client.global` are used by all requests that you send after it from the same project. They are kept in memory until you close the project, and never saved. If a name has several values, the selected environment comes first, then `client.global`, then the file, then `request.variables`.

The **Tests** tab of the tool window shows the results of tests, the lines that scripts logged and their errors.

Scripts run only as a part of a request that you send, and only in a project that you trust. They cannot read files, start programs, use the network or see the environment variables of your computer. A script file must be inside the project. These limits apply:

- Each script can run for half a second and use 64 MB of memory. **Stop** ends it earlier.
- The scripts of a request can log 1 MB of text.
- `client.global` can hold 16 MB, and a script can set 1000 different values.

**Convert to cURL and Copy** runs no scripts, so it refuses a request with a script before it.

## Read the response {#response}

The HTTP Client tool window opens when a request is sent. It lists the requests on the left, newest first, and shows the selected one:

- **Response**: the body. JSON, XML and HTML are indented; **Show Raw** shows them as received. Images are shown as images. Of other binary content you see the type and the size.
- **Headers**: the headers of the response.
- **Request**: the request as it was sent.
- **Tests**: what the [scripts](#scripts) of the request reported. Only requests with scripts have this tab.

The line above shows the status, the time and the size, followed by the redirects. Use the buttons to find text, to copy what is shown, or to save the body to a file.

One IDE receives up to 16 MB of a body and shows up to 4 MB of it. A message says when something is missing.

## What is kept {#history}

One IDE keeps the last 100 requests of each project with their responses, up to 100 MB. They are in its data folder, readable only by you, and never in the project.

Some values are replaced by `***` before they are saved:

- the `Authorization`, `Proxy-Authorization`, `Cookie`, `Set-Cookie`, `X-Api-Key` and `X-Auth-Token` headers
- values from the private environment file, and values that scripts set, that are at least four characters long
- the password in a URL

Everything else is saved as it is. **The body of a response is saved as received**, so a token that a server returns is in the history, even if a script reads it from there. So is a secret that you write directly into a URL or a body.

To delete the history of the project, click **Clear History** in the tool window. To keep nothing on disk, turn off `save_history` in the [settings](./reference/all-settings.md#http-client). This does not delete what was saved before.

## Connections {#connections}

- TLS certificates are always checked.
- Up to 50 redirects are followed. `Authorization` and `Cookie` headers, and headers with a value from the private environment file or a script, are not sent on to another host.
- Cookies are not kept between requests.
- The [`proxy`](./reference/all-settings.md#proxy) setting applies, except to servers on this computer.
- Connecting times out after 30 seconds. There is no limit for the response: stop it yourself.

## Not supported {#limits}

- In scripts: `import` and `require`, promises and timers, `jwt`, `crypto.subtle`, `client.variables`, and `request` or `crypto` after the response.
- Values from the response of another request, such as `{{login.response.body.token}}`.
- Saving a response with `>>`, turning off redirects or the check of certificates, client certificates, and proxy configuration (PAC) files.
- Responses compressed with Brotli. One IDE does not ask servers for them.
- WebSocket and gRPC requests.
