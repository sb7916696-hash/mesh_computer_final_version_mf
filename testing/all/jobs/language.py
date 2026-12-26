import torch
from transformers import GPT2Config, GPT2LMHeadModel
from common import who
torch.manual_seed(1)
model = GPT2LMHeadModel(GPT2Config(vocab_size=500, n_positions=128, n_embd=256, n_layer=4, n_head=4, bos_token_id=0, eos_token_id=1))
words = torch.arange(128).repeat(8, 1); step = torch.optim.AdamW(model.parameters(), 1e-3)
for _ in range(40): loss = model(words, labels=words).loss; step.zero_grad(); loss.backward(); step.step()
print("text", model.generate(words[:1, :5], max_new_tokens=5, do_sample=False)[0].tolist()); who()
