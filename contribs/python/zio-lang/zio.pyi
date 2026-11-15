"""zio —— Zio Lisp 的 Python 反向绑定（pyo3）。

用法::

    import zio

    zio.eval("(+ 1 2)")            # => "3"
    s = zio.Session()
    s.eval("(defn f [x] (* x 2))") # 顶层定义跨 eval 保留
    s.eval("(f 21)")               # => "42"
    s.eval_capture('(println "hi")7')  # {"value": "7", "output": ["hi"], "error": None}

线程模型：Session 只能在创建它的线程上使用（内部状态非 Send）；
跨线程请把源码交给会话所在的线程驱动。会话零能力 fail-closed：
无文件、无网络、无 stdin，require 只认内联 (module ...) 形式。
"""

from typing import Any

class ZioError(Exception):
    """zio 求值失败。消息是 EvalError 的 Display 文本（含 span 位置后缀）。"""

def eval(source: str) -> str:
    """一次性求值：每次调用新建上下文，返回最后一个值的 repr。

    字符串值的 repr 是带引号的字面量（如 `"hi"`）。print/println 直写
    进程 stdout。求值失败抛 ZioError。
    """
    ...

class Session:
    """持久求值会话：单一 EvalContext 贯穿生命周期。

    defn / defvar 等顶层定义跨 eval 保留；reset() 丢弃全部状态。
    unsendable——跨线程使用会被 pyo3 拒绝。
    """

    def __init__(self) -> None: ...

    def eval(self, source: str) -> str:
        """求值并返回最后一个值的 repr；失败抛 ZioError。"""
        ...

    def eval_capture(self, source: str) -> dict[str, Any]:
        """求值并捕获本次输出，返回 {"value": str | None,
        "output": list[str], "error": str | None}。

        与 wasm eval_capture 同构：错误以数据返回（error 字段），
        不抛异常；捕获期间 print/println 不落 stdout。
        """
        ...

    def reset(self) -> None:
        """重置会话：丢弃全部定义，重新装配 stdlib；能力面不变。"""
        ...
