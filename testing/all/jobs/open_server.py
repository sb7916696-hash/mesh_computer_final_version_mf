import http.server, socket


class Page(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.end_headers()
        self.wfile.write(f"ran on {socket.gethostname()} at {self.server.socket.getsockname()[0]}".encode())


http.server.ThreadingHTTPServer(("", 18794), Page).serve_forever()
