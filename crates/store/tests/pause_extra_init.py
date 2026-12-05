#!/usr/bin/env python3
"""Deterministic first-use race measurement for the *own* synthetic Rust test child.

Linux x86_64 only; requires Python, nm, and permission to trace a spawned child.
Build the store unit tests, then pass their executable and an output log:
  cargo test --locked -p writepilot-store --lib --no-run
  python3 crates/store/tests/pause_extra_init.py target/debug/deps/writepilot_store-<hash> result.log

The SQLCipher extra-init entry point is paused for 250 ms, after SQLite has published its initialized flag.
The other 31 threads must wait until initialization finishes before keying their own in-memory databases.
No installed application, existing process, database file, or user key is accessed. No vendor code is changed.
This is a focused native measurement, separate from the portable cargo regression; it fails if ptrace is unavailable.
"""
import ctypes, os, platform, signal, subprocess, sys, time
from pathlib import Path
if sys.platform != "linux" or platform.machine() != "x86_64":
 raise SystemExit("requires Linux x86_64")
if len(sys.argv) != 3:
 raise SystemExit("usage: pause_extra_init.py STORE_TEST_BINARY OUTPUT_LOG")
binary=Path(sys.argv[1]).resolve()
log=Path(sys.argv[2]).resolve()
libc=ctypes.CDLL(None,use_errno=True)
libc.ptrace.restype=ctypes.c_long
libc.ptrace.argtypes=[ctypes.c_uint,ctypes.c_int,ctypes.c_void_p,ctypes.c_void_p]
def trace(request,tid,address=0,data=0):
 ctypes.set_errno(0)
 value=libc.ptrace(request,tid,ctypes.c_void_p(address),data if not isinstance(data,int) else ctypes.c_void_p(data))
 error=ctypes.get_errno()
 if value==-1 and error: raise OSError(error,os.strerror(error))
 return value
class Registers(ctypes.Structure):
 _fields_=[(name,ctypes.c_ulonglong) for name in 'r15 r14 r13 r12 rbp rbx r11 r10 r9 r8 rax rcx rdx rsi rdi orig_rax rip cs eflags rsp ss fs_base gs_base ds es fs gs'.split()]
def child_trace(): trace(0,0)
with log.open('wb') as stream:
 child=subprocess.Popen([str(binary),'--exact','tests::first_parallel_opens_wait_for_sqlcipher_initialization','--nocapture'],stdout=stream,stderr=subprocess.STDOUT,env=dict(os.environ,WRITEPILOT_STORE_FIRST_OPEN_CHILD='1'),preexec_fn=child_trace)
 pid,status=os.waitpid(child.pid,0)
 assert os.WIFSTOPPED(status)
 trace(0x4200,pid,0,0x8|0x100000)
 symbol=next(int(line.split()[0],16) for line in subprocess.check_output(['nm',str(binary)],text=True).splitlines() if line.endswith(' T sqlcipher_extra_init'))
 base=next(int(line.split('-')[0],16) for line in Path(f'/proc/{pid}/maps').read_text().splitlines() if str(binary) in line and line.split()[2]=='00000000')
 address=base+symbol
 word=trace(1,pid,address)
 trace(4,pid,address,(word & ((1<<64)-1) & ~255)|0xcc)
 trace(7,pid)
 live={pid}; held=None; held_at=0; paused=False; end=None; started=time.monotonic()
 while live and time.monotonic()-started<15:
  if held is not None and time.monotonic()-held_at>=0.25:
   trace(7,held); held=None
  try: tid,status=os.waitpid(-1,os.WNOHANG|0x40000000)
  except ChildProcessError: break
  if not tid: time.sleep(0.002); continue
  live.add(tid)
  if os.WIFEXITED(status) or os.WIFSIGNALED(status):
   live.discard(tid)
   if tid==pid: end=os.waitstatus_to_exitcode(status)
   continue
  event=status>>16
  sig=os.WSTOPSIG(status)
  if event==3:
   new=ctypes.c_ulonglong();trace(0x4201,tid,0,ctypes.byref(new));live.add(new.value)
   trace(7,tid);continue
  if sig==signal.SIGTRAP and event==0 and not paused:
   regs=Registers();trace(12,tid,0,ctypes.byref(regs))
   if regs.rip==address+1:
    trace(4,tid,address,word & ((1<<64)-1));regs.rip=address;trace(13,tid,0,ctypes.byref(regs))
    held=tid;held_at=time.monotonic();paused=True;continue
  trace(7,tid,0,0 if sig in (signal.SIGTRAP,signal.SIGSTOP) else sig)
 if live:
  os.kill(pid,signal.SIGKILL)
  raise RuntimeError('timed out waiting for traced child')
 assert paused,'extra-init breakpoint was not reached'
 print(f'extra_init_paused_ms=250 child_exit={end} log={log}',flush=True)
 sys.exit(0 if end==0 else 1)
