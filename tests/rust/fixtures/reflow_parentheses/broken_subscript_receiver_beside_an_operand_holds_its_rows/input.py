value = (
    table[alpha,
        item.name].first(
        fetch(alpha).value
    )
    or b
)
