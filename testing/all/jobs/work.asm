; Counts down from 24 thousand million in 64-bit steps, then says so.
default rel
global main
extern puts, getenv, printf
section .data
  done db "counted to zero", 0
  key db "COMPUTERNAME", 0
  text db "ran on %s", 10, 0
section .text
main:
  sub rsp, 40
  mov rax, 24000000000
again:
  dec rax
  jnz again
  lea rcx, [done]
  call puts
  lea rcx, [key]
  call getenv
  mov rdx, rax
  lea rcx, [text]
  call printf
  xor eax, eax
  add rsp, 40
  ret
