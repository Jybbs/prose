value = (
    [item.name
        for item in fetch(alpha)].first(
        fetch(alpha).value
    )
    or b
)
