let scale: Double = 2.5

func add(_ a: Int, _ b: Int) -> Int {
    return a + b
}

func fib(_ n: Int) -> Int {
    var a = 0
    var b = 1
    var i = 0
    while i < n {
        let next = a + b
        a = b
        b = next
        i += 1
    }
    return a
}

func area(_ w: Double, _ h: Double) -> Double {
    return w * h * scale
}

func classify(_ x: Int) -> Int {
    if x > 0 {
        return 1
    } else if x < 0 {
        return -1
    }
    return 0
}

func sumTo(_ n: Int) -> Int {
    var t = 0
    for i in 1...n {
        t += i
    }
    return t
}

func total(_ n: Int) -> Int {
    var sum = 0
    for i in 1..<n + 1 {
        sum += i
    }
    return sum
}

func rem(_ a: Int, _ b: Int) -> Int {
    return a % b
}

func run(_ start: Int, _ step: Int) -> Int {
    return add(add(start, step), step)
}

func isBig(_ n: Int) -> Int {
    return n > 100 ? 1 : 0
}

func greet(_ name: String) -> String {
    return name
}

func shout(_ name: String) -> String {
    return name + "!"
}
