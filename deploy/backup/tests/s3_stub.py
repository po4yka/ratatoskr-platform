"""The part of S3 that AWS CLI needs here, on a local port, with the lock of a bucket.

A lock of the provider refuses to overwrite or delete an object, so a second write of one name fails.
"""

import http.server
import re
import threading
import urllib.parse
from xml.sax.saxutils import escape


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_args):
        pass

    def answer(self, status, body=b"", headers=()):
        self.send_response(status)
        for name, value in headers:
            self.send_header(name, value)
        if not any(name == "Content-Length" for name, _ in headers):
            self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)

    def refuse(self, status, code):
        self.answer(status, f"<Error><Code>{code}</Code><Message>{code}</Message></Error>".encode())

    def parts(self):
        url = urllib.parse.urlsplit(self.path)
        query = dict(urllib.parse.parse_qsl(url.query, keep_blank_values=True))
        return urllib.parse.unquote(url.path).lstrip("/"), query

    def body(self):
        return self.rfile.read(int(self.headers.get("Content-Length", 0)))

    def do_PUT(self):
        key, query = self.parts()
        body, server = self.body(), self.server
        if server.refuse_writes:
            self.refuse(403, "AccessDenied")
        elif "uploadId" in query:
            server.uploads[query["uploadId"]][int(query["partNumber"])] = body
            self.answer(200, headers=[("ETag", '"part"')])
        elif key in server.objects:
            self.refuse(409, "ObjectLockedByBucketPolicy")
        else:
            server.objects[key] = body
            self.answer(200, headers=[("ETag", '"object"')])

    def do_POST(self):
        key, query = self.parts()
        self.body()
        uploads = self.server.uploads
        if "uploads" in query:
            upload = str(len(uploads) + 1)
            uploads[upload] = {}
            answer = f"<UploadId>{upload}</UploadId>"
            self.answer(200, f"<InitiateMultipartUploadResult>{answer}</InitiateMultipartUploadResult>".encode())
        elif key in self.server.objects:
            self.refuse(409, "ObjectLockedByBucketPolicy")
        else:
            received = uploads[query["uploadId"]]
            self.server.objects[key] = b"".join(received[part] for part in sorted(received))
            self.answer(200, b"<CompleteMultipartUploadResult><ETag>x</ETag></CompleteMultipartUploadResult>")

    def do_GET(self):
        key, query = self.parts()
        if "list-type" in query:
            self.list_objects(key.strip("/"), query)
            return
        content = self.server.objects.get(key)
        if content is None:
            self.refuse(404, "NoSuchKey")
            return
        size, status = len(content), 200
        headers = [("ETag", '"object"'), ("Last-Modified", "Fri, 25 Dec 2026 00:00:00 GMT")]
        wanted = re.fullmatch(r"bytes=(\d+)-(\d*)", self.headers.get("Range", ""))
        if wanted:
            first = int(wanted[1])
            last = min(int(wanted[2] or size - 1), size - 1)
            content, status = content[first : last + 1], 206
            headers.append(("Content-Range", f"bytes {first}-{last}/{size}"))
        self.answer(status, content, [*headers, ("Content-Length", str(len(content)))])

    do_HEAD = do_GET

    def list_objects(self, bucket, query):
        """Two names in a page, so that a caller which reads one page only fails its test."""
        start = f"{bucket}/{query.get('prefix', '')}"
        names = sorted(name for name in self.server.objects if name.startswith(start))
        after = query.get("continuation-token", "")
        names = [name for name in names if name > after]
        page, more = names[:2], len(names) > 2
        contents = "".join(
            f"<Contents><Key>{escape(name[len(bucket) + 1 :])}</Key>"
            f"<LastModified>2026-12-25T00:00:00.000Z</LastModified>"
            f"<Size>{len(self.server.objects[name])}</Size></Contents>"
            for name in page
        )
        token = f"<NextContinuationToken>{escape(page[-1])}</NextContinuationToken>" if more else ""
        self.answer(
            200,
            f"<ListBucketResult><IsTruncated>{str(more).lower()}</IsTruncated>{token}{contents}"
            f"</ListBucketResult>".encode(),
        )


def start():
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.objects, server.uploads, server.refuse_writes = {}, {}, False
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server
