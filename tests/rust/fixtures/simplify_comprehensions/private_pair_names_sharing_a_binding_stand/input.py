class Table:
    shared = {__key: _Table__key for __key, _Table__key in [[1, 2]]}
    called = dict((__key, _Table__key) for __key, _Table__key in [[1, 2]])
    distinct = {__key: __value for __key, __value in [[1, 2]]}
