interface DismissedHover {
  dismiss: () => void
  enter: (element: HTMLElement | null) => boolean
  leave: () => void
  move: (element: HTMLElement | null) => boolean
}

// A layout shift can send a mouseover for a neighboring trigger without moving
// the pointer. After dismissal, enter blocks every trigger until the pointer
// moves off the dismissed one or leaves. Since mouseover precedes pointermove,
// move reports when to show the trigger whose mouseover was just blocked.
export function useDismissedHover(): DismissedHover {
  let dismissed: HTMLElement | null = null
  let pointed: HTMLElement | null = null
  return {
    dismiss: () => {
      dismissed = pointed
    },
    move: element => {
      if (!dismissed || element === dismissed) return false
      dismissed = null
      return element !== null && element === pointed
    },

    enter: element => {
      pointed = element
      return element !== null && dismissed !== null
    },

    leave: () => {
      dismissed = null
      pointed = null
    }
  }
}
