const val Scale = 2.5

fun add(a: Int, b: Int): Int {
    return a + b
}

fun fib(n: Int): Int {
    var a = 0
    var b = 1
    var i = 0
    while (i < n) {
        val next = a + b
        a = b
        b = next
        i++
    }
    return a
}

fun area(w: Double, h: Double): Double {
    return w * h * Scale
}

fun classify(x: Int): Int {
    if (x > 0) {
        return 1
    } else if (x < 0) {
        return -1
    }
    return 0
}

fun sumTo(n: Int): Int {
    var t = 0
    for (i in 1..n) {
        t += i
    }
    return t
}

fun total(n: Int): Int {
    var sum = 0
    for (i in 1 until n + 1) {
        sum += i
    }
    return sum
}

fun rem(a: Int, b: Int): Int {
    return a % b
}

fun run(start: Int, step: Int): Int {
    return add(add(start, step), step)
}

fun isBig(n: Int): Int = if (n > 100) 1 else 0

fun choose(flag: Boolean, x: Int): Int {
    return if (flag) x else -x
}

fun greet(name: String): String {
    return name
}

fun shout(name: String): String {
    return name + "!"
}
