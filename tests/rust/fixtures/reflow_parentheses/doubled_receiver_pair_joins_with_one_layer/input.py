value = (
    (server.up or server.warm)
)[key]
total = (
    (server.up or server.warm)
)[key] + offset
