"""About 30 seconds of work that says which laptop did it."""
import socket
import time

end = time.time() + 30
total = 0
while time.time() < end:
    total += sum(i * i for i in range(10000))
print("This job ran on:", socket.gethostname())
