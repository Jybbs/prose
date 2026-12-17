ready = (
    ((server.up or server.warm).ready)
    and cache.warm
)
