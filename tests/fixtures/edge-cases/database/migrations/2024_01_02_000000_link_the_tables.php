<?php

use Illuminate\Database\Migrations\Migration;
use Illuminate\Database\Schema\Blueprint;
use Illuminate\Support\Facades\Schema;

return new class extends Migration
{
    public function up(): void
    {
        Schema::table('accounts', function (Blueprint $table) {
            $table->foreignId('budget_id')->nullable()->constrained();
            $table->foreignId('category_id')->nullable()->constrained();
            $table->foreignId('currency_id')->nullable()->constrained();
            $table->foreignId('invoice_id')->nullable()->constrained();
            $table->foreignId('payee_id')->nullable()->constrained();
            $table->foreignId('project_id')->nullable()->constrained();
            $table->foreignId('tag_id')->nullable()->constrained();
        });
        Schema::table('budgets', function (Blueprint $table) {
            $table->foreignId('account_id')->nullable()->constrained();
            $table->foreignId('category_id')->nullable()->constrained();
            $table->foreignId('currency_id')->nullable()->constrained();
            $table->foreignId('invoice_id')->nullable()->constrained();
            $table->foreignId('payee_id')->nullable()->constrained();
            $table->foreignId('project_id')->nullable()->constrained();
            $table->foreignId('tag_id')->nullable()->constrained();
        });
        Schema::table('categories', function (Blueprint $table) {
            $table->foreignId('account_id')->nullable()->constrained();
            $table->foreignId('budget_id')->nullable()->constrained();
            $table->foreignId('currency_id')->nullable()->constrained();
            $table->foreignId('invoice_id')->nullable()->constrained();
            $table->foreignId('payee_id')->nullable()->constrained();
            $table->foreignId('project_id')->nullable()->constrained();
            $table->foreignId('tag_id')->nullable()->constrained();
        });
        Schema::table('currencies', function (Blueprint $table) {
            $table->foreignId('account_id')->nullable()->constrained();
            $table->foreignId('budget_id')->nullable()->constrained();
            $table->foreignId('category_id')->nullable()->constrained();
            $table->foreignId('invoice_id')->nullable()->constrained();
            $table->foreignId('payee_id')->nullable()->constrained();
            $table->foreignId('project_id')->nullable()->constrained();
            $table->foreignId('tag_id')->nullable()->constrained();
        });
        Schema::table('invoices', function (Blueprint $table) {
            $table->foreignId('account_id')->nullable()->constrained();
            $table->foreignId('budget_id')->nullable()->constrained();
            $table->foreignId('category_id')->nullable()->constrained();
            $table->foreignId('currency_id')->nullable()->constrained();
            $table->foreignId('payee_id')->nullable()->constrained();
            $table->foreignId('project_id')->nullable()->constrained();
            $table->foreignId('tag_id')->nullable()->constrained();
        });
        Schema::table('payees', function (Blueprint $table) {
            $table->foreignId('account_id')->nullable()->constrained();
            $table->foreignId('budget_id')->nullable()->constrained();
            $table->foreignId('category_id')->nullable()->constrained();
            $table->foreignId('currency_id')->nullable()->constrained();
            $table->foreignId('invoice_id')->nullable()->constrained();
            $table->foreignId('project_id')->nullable()->constrained();
            $table->foreignId('tag_id')->nullable()->constrained();
        });
        Schema::table('projects', function (Blueprint $table) {
            $table->foreignId('account_id')->nullable()->constrained();
            $table->foreignId('budget_id')->nullable()->constrained();
            $table->foreignId('category_id')->nullable()->constrained();
            $table->foreignId('currency_id')->nullable()->constrained();
            $table->foreignId('invoice_id')->nullable()->constrained();
            $table->foreignId('payee_id')->nullable()->constrained();
            $table->foreignId('tag_id')->nullable()->constrained();
        });
        Schema::table('tags', function (Blueprint $table) {
            $table->foreignId('account_id')->nullable()->constrained();
            $table->foreignId('budget_id')->nullable()->constrained();
            $table->foreignId('category_id')->nullable()->constrained();
            $table->foreignId('currency_id')->nullable()->constrained();
            $table->foreignId('invoice_id')->nullable()->constrained();
            $table->foreignId('payee_id')->nullable()->constrained();
            $table->foreignId('project_id')->nullable()->constrained();
            $table->string('displayName');
        });
    }
};
