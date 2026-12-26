import socket
from fastapi import FastAPI
app = FastAPI()
@app.get("/")
def home(): return {"ran on": socket.gethostname()}
