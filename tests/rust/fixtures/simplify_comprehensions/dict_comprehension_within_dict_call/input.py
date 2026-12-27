def index(lines):
    return dict({key: value for key, value in [line.split("=") for line in lines]})
