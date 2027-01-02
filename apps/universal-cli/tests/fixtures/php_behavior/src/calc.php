<?php
const SCALE = 2.5;

function add(int $a, int $b): int {
    return $a + $b;
}

function fib(int $n): int {
    $a = 0;
    $b = 1;
    $i = 0;
    while ($i < $n) {
        $next = $a + $b;
        $a = $b;
        $b = $next;
        $i++;
    }
    return $a;
}

function area(float $w, float $h): float {
    return $w * $h * SCALE;
}

function classify(int $x): int {
    if ($x > 0) {
        return 1;
    } elseif ($x < 0) {
        return -1;
    }
    return 0;
}

function sumTo(int $n): int {
    $t = 0;
    for ($i = 1; $i <= $n; $i++) {
        $t += $i;
    }
    return $t;
}

function total(int $n): int {
    $sum = 0;
    $i = 1;
    while ($i <= $n) {
        $sum += $i;
        $i++;
    }
    return $sum;
}

function rem(int $a, int $b): int {
    return $a % $b;
}

function run(int $start, int $step): int {
    return add(add($start, $step), $step);
}

function isBig(int $n): int {
    return $n > 100 ? 1 : 0;
}

function greet(string $name): string {
    return $name;
}

function shout(string $name): string {
    return $name . "!";
}
