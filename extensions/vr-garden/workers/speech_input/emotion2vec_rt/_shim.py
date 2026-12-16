"""emotion2vec 独立推理包的最小依赖 shim。

只服务 Emotion2vec.__init__ 的 `OmegaConf.create(model_conf)`：把嵌套 dict 包成
支持属性访问（cfg.modalities.audio.xxx）、`.get(key, default)`、`.items()` 的对象。
FunASR 原始实现用的是 omegaconf，这里不安装整包，只补用到的接口。
"""

class _Cfg(dict):
    def __getattr__(self, name):
        try:
            return self[name]
        except KeyError:
            raise AttributeError(name)

    def __setattr__(self, name, value):
        self[name] = value

    def get(self, key, default=None):
        v = dict.get(self, key, default)
        return _wrap(v)


def _wrap(v):
    if isinstance(v, dict) and not isinstance(v, _Cfg):
        return _Cfg({k: _wrap(x) for k, x in v.items()})
    if isinstance(v, list):
        return [_wrap(x) for x in v]
    return v


class OmegaConf:
    @staticmethod
    def create(obj=None):
        return _wrap(obj if obj is not None else {})


MISSING = "???"
II = "II"


class _Tables:
    def register(self, *args, **kwargs):
        def deco(cls):
            return cls
        return deco


tables = _Tables()
