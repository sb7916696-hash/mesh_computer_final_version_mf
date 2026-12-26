"""A web page that says which laptop serves it."""
import http.server
import socket


class Page(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = f"<h1>Served by {socket.gethostname()}</h1>".encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/html")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


print("Serving on http://127.0.0.1:8765", flush=True)
http.server.ThreadingHTTPServer(("127.0.0.1", 8765), Page).serve_forever()
