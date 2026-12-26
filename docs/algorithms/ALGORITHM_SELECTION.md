# Mesh-Compute Algorithm Research

## Selected Algorithms

| Component | Algorithm | Rationale |
|---|---|---|
| Task queue | Priority scheduling with aging | Prevents starvation, simple, explainable |
| Node eligibility | Capability-based filtering | Hard constraints before scoring |
| Node placement | Predicted Earliest Completion Time | Minimizes end-to-end completion |
| Resource allocation | Multi-dimensional resource vectors | Tracks CPU/RAM/VRAM/storage |
| Execution history | EWMA | Lightweight, adaptive, no ML |
| Failure detection | Heartbeat + threshold suspicion | Simple, configurable |
| Retry control | Exponential backoff with jitter | Avoids thundering herd |

## Excluded (initial)

- Genetic Algorithms, PSO, ACO
- Reinforcement Learning / DQN
- DHT protocols (Kademlia, Chord)
- Consensus (Raft, Paxos, BFT)
- Neural network prediction

These remain in the research roadmap and require demonstrated benefit.
