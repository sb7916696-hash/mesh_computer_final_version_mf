import torch
from common import who
torch.manual_seed(1); card = "cuda" if torch.cuda.is_available() else "cpu"
x = torch.randn(8192, 256, device=card); y = (x[:, :8].sum(1) > 0).long()
net = torch.nn.Sequential(torch.nn.Linear(256, 1024), torch.nn.ReLU(), torch.nn.Linear(1024, 1024), torch.nn.ReLU(), torch.nn.Linear(1024, 2)).to(card)
step = torch.optim.Adam(net.parameters(), 1e-3)
for _ in range(60):
    loss = torch.nn.functional.cross_entropy(net(x), y); step.zero_grad(); loss.backward(); step.step()
print("learned", loss.item() < .1, "on", card); torch.save(net.state_dict(), "out/net.pt"); who()
