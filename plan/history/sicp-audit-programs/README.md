SICP 完备性审核检验程序(2026-11-09,dev @ 45e808c)

运行方式:经干净 worktree 构建的 release 二进制
  s1-hof.zio … s7-amb-cps.zio  = SICP 七大检验(报告 §2)
  ccA/ccB/ccD/cc-probe*.zio    = call-cc 非尾位置 P1 缺陷的最小复现(报告 §3.1)
  bench-2026-11-08.jsonl       = bench.sh 冷窗口原始记录(报告 §4.1)
