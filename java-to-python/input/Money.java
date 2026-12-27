class Money {
    static int add(int a, int b) {
        return a + b;
    }

    static int total(int n) {
        int result = 0;
        int i = 1;
        while (i <= n) {
            result = result + i;
            i = i + 1;
        }
        return result;
    }

    static String greet(String name) {
        return "hello " + name;
    }

    static String classify(int x) {
        if (x > 0) {
            return "positive";
        }
        if (x < 0) {
            return "negative";
        }
        return "zero";
    }
}
