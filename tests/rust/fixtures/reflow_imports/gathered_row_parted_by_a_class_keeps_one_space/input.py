from .log import logger


class ProactorEventLoop(proactor_events.BaseProactorEventLoop):
    x = logger
from . import proactor_events


SelectorEventLoop = _WindowsSelectorEventLoop
class _WindowsSelectorEventLoop(selector_events.BaseSelectorEventLoop):
    pass


class _WindowsSelectorEventLoopPolicy(events._BaseDefaultEventLoopPolicy):
    _loop_factory = SelectorEventLoop
from . import selector_events
